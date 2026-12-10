#!/usr/bin/env python3
"""Prepare an upstream merge, then land only the exact verified candidate."""
import argparse
import json
import os
import re
import shlex
import subprocess
import sys
import time


def git(*args, check=True):
    result = subprocess.run(["git", *args], text=True, capture_output=True)
    if check and result.returncode:
        raise RuntimeError(result.stderr.strip() or result.stdout.strip())
    return result


def ancestor(older, newer):
    result = git("merge-base", "--is-ancestor", older, newer, check=False)
    if result.returncode not in (0, 1):
        raise RuntimeError(result.stderr.strip())
    return result.returncode == 0


def clean():
    if git("status", "--porcelain").stdout.strip():
        raise RuntimeError("Use a clean disposable checkout for fork synchronization")


def resolve_conflicts(command):
    """Let a command resolve the merge in progress; accept it only if nothing is left unresolved."""
    unmerged = list(filter(None, git("diff", "--name-only", "--diff-filter=U", "-z").stdout.split("\0")))
    if not unmerged:
        raise RuntimeError("Merge failed without conflicts")
    print("Merge conflicts in: " + ", ".join(unmerged), file=sys.stderr)
    # stdout carries only this script's JSON result; the resolver's own report goes to the log.
    if subprocess.run(shlex.split(command), stdout=sys.stderr).returncode:
        raise RuntimeError("The conflict resolver failed on merge conflicts in: " + ", ".join(unmerged))
    git("add", "--", *unmerged)
    left = list(filter(None, git("diff", "--name-only", "--diff-filter=U", "-z").stdout.split("\0")))
    marker_check = git("grep", "-n", "--cached", "-E", "^(<<<<<<<|>>>>>>>) ", "--", *unmerged, check=False)
    if marker_check.returncode not in (0, 1):
        raise RuntimeError(marker_check.stderr.strip() or "Cannot check conflict markers")
    markers = marker_check.stdout.strip()
    if left or markers:
        raise RuntimeError("The conflict resolver left conflicts unresolved:\n" + (markers or "\n".join(left)))
    git("commit", "--no-edit")


def prepare(args):
    """Merge upstream into a local candidate branch. Needs no credentials: publish pushes it."""
    base_sha = git("rev-parse", "HEAD").stdout.strip()
    git("fetch", "--no-tags", args.upstream, args.upstream_base)
    upstream = git("rev-parse", "FETCH_HEAD").stdout.strip()
    if ancestor(upstream, "HEAD"):
        return {"changed": False}
    git("switch", "-c", args.branch)
    merged = git("merge", "--no-edit", upstream, check=False)
    if merged.returncode:
        if not args.resolver:
            raise RuntimeError(merged.stderr.strip() or merged.stdout.strip())
        resolve_conflicts(args.resolver)
    sha = git("rev-parse", "HEAD").stdout.strip()
    return {"changed": True, "branch": args.branch, "sha": sha, "base_sha": base_sha}


def publish(args):
    """Push the prepared candidate, only if the local branch is still that exact commit."""
    if not re.fullmatch(r"[0-9a-f]{40,64}", args.sha):
        raise RuntimeError("The candidate must be a full commit SHA")
    if git("rev-parse", "refs/heads/" + args.branch).stdout.strip() != args.sha:
        raise RuntimeError("The candidate branch changed after preparation")
    git("push", "origin", f"{args.sha}:refs/heads/{args.branch}")
    return {"published": True, "branch": args.branch, "sha": args.sha}


def github_api(method, path, body=None):
    """Call the repository API with the workflow's GitHub credentials."""
    repository = os.environ.get("GITHUB_REPOSITORY")
    if not repository or not re.fullmatch(r"[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+", repository):
        raise RuntimeError("GITHUB_REPOSITORY must name the fork")
    command = ["gh", "api", "--method", method, f"repos/{repository}/{path}"]
    if body is not None:
        command.extend(["--input", "-"])
    result = subprocess.run(command, input=json.dumps(body) if body is not None else None,
                            text=True, capture_output=True)
    if result.returncode:
        raise RuntimeError(result.stderr.strip() or result.stdout.strip())
    return json.loads(result.stdout)


def land(args):
    if not re.fullmatch(r"[0-9a-f]{40,64}", args.sha) or not re.fullmatch(r"[0-9a-f]{40,64}", args.base_sha):
        raise RuntimeError("The verified candidate and base must be full commit SHAs")
    git("fetch", "--no-tags", "origin",
        f"refs/heads/{args.base}:refs/remotes/origin/{args.base}",
        f"refs/heads/{args.branch}:refs/remotes/origin/{args.branch}")
    candidate = git("rev-parse", "refs/remotes/origin/" + args.branch).stdout.strip()
    if candidate != args.sha:
        raise RuntimeError("The candidate changed after verification")
    if not ancestor(args.base_sha, candidate):
        raise RuntimeError("The verified candidate does not include its recorded base")

    pull = github_api("POST", "pulls", {"title": "Sync upstream into develop", "head": args.branch,
                                       "base": args.base, "body": f"Verified upstream candidate: {args.sha}"})
    number = pull["number"]
    for attempt in range(15):
        pull = github_api("GET", f"pulls/{number}")
        if pull["head"]["sha"] != args.sha or pull["base"]["sha"] != args.base_sha:
            raise RuntimeError(f"PR #{number} changed after verification; do not merge it")
        if pull["mergeable"] is False:
            raise RuntimeError(f"PR #{number} is not mergeable; resolve it manually")
        if pull["mergeable"] is True:
            break
        if attempt < 14:
            time.sleep(2)
    else:
        raise RuntimeError(f"GitHub did not compute mergeability for PR #{number} in time")
    # The API guards the head atomically, but does not offer a base-SHA guard.
    merged = github_api("PUT", f"pulls/{number}/merge", {"sha": args.sha, "merge_method": "merge"})
    if not merged.get("merged"):
        raise RuntimeError(f"PR #{number} was not merged")
    cleanup = git("push", f"--force-with-lease=refs/heads/{args.branch}:{args.sha}",
                  "origin", f":refs/heads/{args.branch}", check=False)
    if cleanup.returncode:
        print("The merge landed, but candidate branch cleanup failed: " + cleanup.stderr.strip(), file=sys.stderr)
    return {"landed": True, "sha": candidate, "branchDeleted": cleanup.returncode == 0, "pull": number}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", choices=["prepare", "publish", "land"])
    parser.add_argument("--upstream", default="https://github.com/herdrdev/herdr-core.git")
    parser.add_argument("--upstream-base", default="master")
    parser.add_argument("--base", default="develop")
    parser.add_argument("--branch", required=True)
    parser.add_argument("--sha")
    parser.add_argument("--base-sha")
    parser.add_argument("--resolver", help="command that resolves merge conflicts in the working tree; its result is checked and committed")
    args = parser.parse_args()
    if not args.branch.startswith("automation/upstream-"):
        parser.error("Candidate branches must start with automation/upstream-")
    git("check-ref-format", "--branch", args.branch)
    git("check-ref-format", "--branch", args.base)
    if args.action != "prepare" and not args.sha:
        parser.error(args.action + " requires --sha")
    if args.action == "land" and not args.base_sha:
        parser.error("land requires --base-sha")
    clean()
    print(json.dumps({"prepare": prepare, "publish": publish, "land": land}[args.action](args)))


def report(message):
    """Print a failure; in GitHub Actions as an error annotation, which the upstream sync alert quotes as the cause."""
    if os.environ.get("GITHUB_ACTIONS") == "true":
        message = "::error title=Upstream sync::" + message.replace("%", "%25").replace("\r", "%0D").replace("\n", "%0A")
    print(message, file=sys.stderr)


if __name__ == "__main__":
    try:
        main()
    except RuntimeError as error:
        report(str(error))
        sys.exit(1)
