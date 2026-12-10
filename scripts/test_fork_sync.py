import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest

SCRIPT = Path(__file__).with_name("fork-sync.py")
RESOLVER = SCRIPT.with_name("fork-resolve-conflicts")


def git(where, *args):
    return subprocess.check_output(["git", "-C", str(where), *args], text=True, stderr=subprocess.DEVNULL).strip()


class ForkSync(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory(prefix="herdr-fork-sync-")
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.upstream = self.root / "upstream"
        self.upstream.mkdir()
        git(self.upstream, "init", "-b", "master")
        self.identity(self.upstream)
        self.commit(self.upstream, "base.txt", "base")
        self.fork = self.root / "fork.git"
        git(self.root, "clone", "--bare", str(self.upstream), str(self.fork))
        self.work = self.root / "work"
        git(self.root, "clone", str(self.fork), str(self.work))
        self.identity(self.work)
        git(self.work, "switch", "-c", "develop")
        self.commit(self.work, "fork.txt", "fork support")
        git(self.work, "push", "origin", "develop")
        self.before = git(self.fork, "rev-parse", "develop")
        self.bin = self.root / "bin"
        self.bin.mkdir()
        fake_gh = self.bin / "gh"
        fake_gh.write_text('''#!/usr/bin/env python3
import json, os, subprocess, sys

def git(*args):
    return subprocess.check_output(["git", "--git-dir", os.environ["FAKE_FORK"], *args], text=True).strip()

method, path = sys.argv[3:5]
body = json.load(sys.stdin) if "--input" in sys.argv else None
with open(os.environ["FAKE_LOG"], "a") as log:
    log.write(json.dumps({"method": method, "path": path, "body": body}) + "\\n")
branch = "automation/upstream-test"
head = git("rev-parse", "refs/heads/" + branch)
base = git("rev-parse", "refs/heads/develop")
if method == "POST":
    result = {"number": 1}
elif method == "GET":
    with open(os.environ["FAKE_LOG"]) as log:
        gets = sum(json.loads(line)["method"] == "GET" for line in log)
    head = os.environ.get("FAKE_HEAD_SHA", head)
    base = os.environ.get("FAKE_BASE_SHA", base)
    if gets > 1:
        head = os.environ.get("FAKE_HEAD_AFTER_WAIT", head)
        base = os.environ.get("FAKE_BASE_AFTER_WAIT", base)
    pending = int(os.environ.get("FAKE_PENDING_GETS", "0"))
    mergeable = None if gets <= pending else os.environ.get("FAKE_MERGEABLE", "true") == "true"
    result = {"head": {"sha": head}, "base": {"sha": base}, "mergeable": mergeable}
elif method == "PUT":
    if body["sha"] != os.environ.get("FAKE_HEAD_AT_MERGE", head) or body["merge_method"] != "merge":
        sys.exit(1)
    env = {**os.environ, "GIT_AUTHOR_NAME": "Test", "GIT_AUTHOR_EMAIL": "test@example.invalid",
           "GIT_COMMITTER_NAME": "Test", "GIT_COMMITTER_EMAIL": "test@example.invalid"}
    tree = git("rev-parse", head + "^{tree}")
    merge = subprocess.check_output(["git", "--git-dir", os.environ["FAKE_FORK"], "commit-tree", tree,
                                     "-p", base, "-p", head, "-m", "Merge PR"], env=env, text=True).strip()
    git("update-ref", "refs/heads/develop", merge, base)
    result = {"merged": True, "sha": merge}
else:
    sys.exit(1)
print(json.dumps(result))
''')
        fake_gh.chmod(0o755)
        self.log = self.root / "github.jsonl"

    def identity(self, repo):
        git(repo, "config", "user.email", "test@example.invalid")
        git(repo, "config", "user.name", "Test")

    def commit(self, repo, file, value):
        (repo / file).write_text(value)
        git(repo, "add", file)
        git(repo, "commit", "-m", "fixture")

    def sync(self, *args, ok=True, env_override=None):
        env = {**os.environ, "PATH": str(self.bin) + os.pathsep + os.environ["PATH"],
               "GITHUB_REPOSITORY": "owner/fork", "FAKE_FORK": str(self.fork), "FAKE_LOG": str(self.log),
               **(env_override or {})}
        result = subprocess.run(["python3", str(SCRIPT), *args], cwd=self.work, text=True, capture_output=True, env=env)
        if ok:
            self.assertEqual(result.returncode, 0, result.stderr)
            return json.loads(result.stdout)
        self.assertNotEqual(result.returncode, 0)

    def prepare(self, *args, ok=True):
        return self.sync("prepare", "--upstream", str(self.upstream), "--branch", "automation/upstream-test", *args, ok=ok)

    def publish(self, candidate, ok=True):
        return self.sync("publish", "--branch", candidate["branch"], "--sha", candidate["sha"], ok=ok)

    def remote_candidates(self):
        return git(self.fork, "for-each-ref", "--format=%(refname)", "refs/heads/automation/")

    def test_verified_candidate_keeps_fork_changes_and_lands_through_a_pr(self):
        master = git(self.fork, "rev-parse", "master")
        self.commit(self.upstream, "upstream.txt", "new upstream")
        candidate = self.prepare()
        self.assertTrue(candidate["changed"])
        self.assertEqual(candidate["base_sha"], self.before)
        self.assertEqual(git(self.work, "show", candidate["sha"] + ":fork.txt"), "fork support")
        self.assertEqual(git(self.fork, "rev-parse", "develop"), self.before)
        self.assertEqual(self.remote_candidates(), "", "prepare pushes nothing")
        self.publish(candidate)
        landed = self.sync("land", "--branch", candidate["branch"], "--sha", candidate["sha"], "--base-sha", candidate["base_sha"])
        self.assertTrue(landed["landed"])
        merge = git(self.fork, "rev-parse", "develop")
        self.assertEqual(git(self.fork, "rev-list", "--parents", "-n1", merge).split(), [merge, self.before, candidate["sha"]])
        self.assertEqual(git(self.fork, "show", "develop:upstream.txt"), "new upstream")
        self.assertEqual(git(self.fork, "rev-parse", "master"), master)
        calls = [json.loads(line) for line in self.log.read_text().splitlines()]
        self.assertEqual([call["method"] for call in calls], ["POST", "GET", "PUT"])
        self.assertEqual(calls[0]["body"]["base"], "develop")
        self.assertEqual(calls[-1]["body"], {"sha": candidate["sha"], "merge_method": "merge"})
        self.assertEqual(self.remote_candidates(), "")

    def test_pr_base_or_head_change_prevents_merge(self):
        self.commit(self.upstream, "upstream.txt", "new upstream")
        candidate = self.prepare()
        self.publish(candidate)
        for key in ("FAKE_HEAD_SHA", "FAKE_BASE_SHA"):
            with self.subTest(key=key):
                self.log.unlink(missing_ok=True)
                self.sync("land", "--branch", candidate["branch"], "--sha", candidate["sha"],
                          "--base-sha", candidate["base_sha"], ok=False, env_override={key: "0" * 40})
                calls = [json.loads(line) for line in self.log.read_text().splitlines()]
                self.assertEqual([call["method"] for call in calls], ["POST", "GET"])
                self.assertEqual(git(self.fork, "rev-parse", "develop"), self.before)

    def test_waits_until_github_computes_mergeability(self):
        self.commit(self.upstream, "upstream.txt", "new upstream")
        candidate = self.prepare()
        self.publish(candidate)
        landed = self.sync("land", "--branch", candidate["branch"], "--sha", candidate["sha"],
                           "--base-sha", candidate["base_sha"], env_override={"FAKE_PENDING_GETS": "1"})
        calls = [json.loads(line) for line in self.log.read_text().splitlines()]
        self.assertTrue(landed["landed"])
        self.assertEqual([call["method"] for call in calls], ["POST", "GET", "GET", "PUT"])

    def test_changes_while_waiting_for_mergeability_prevent_merge(self):
        self.commit(self.upstream, "upstream.txt", "new upstream")
        candidate = self.prepare()
        self.publish(candidate)
        for key in ("FAKE_HEAD_AFTER_WAIT", "FAKE_BASE_AFTER_WAIT"):
            with self.subTest(key=key):
                self.log.unlink(missing_ok=True)
                self.sync("land", "--branch", candidate["branch"], "--sha", candidate["sha"],
                          "--base-sha", candidate["base_sha"], ok=False,
                          env_override={"FAKE_PENDING_GETS": "1", key: "0" * 40})
                calls = [json.loads(line) for line in self.log.read_text().splitlines()]
                self.assertEqual([call["method"] for call in calls], ["POST", "GET", "GET"])
                self.assertEqual(git(self.fork, "rev-parse", "develop"), self.before)

    def test_mergeability_timeout_leaves_pr_open(self):
        self.commit(self.upstream, "upstream.txt", "new upstream")
        candidate = self.prepare()
        self.publish(candidate)
        self.sync("land", "--branch", candidate["branch"], "--sha", candidate["sha"],
                  "--base-sha", candidate["base_sha"], ok=False, env_override={"FAKE_PENDING_GETS": "100"})
        calls = [json.loads(line) for line in self.log.read_text().splitlines()]
        self.assertEqual([call["method"] for call in calls], ["POST"] + ["GET"] * 15)
        self.assertEqual(git(self.fork, "rev-parse", "develop"), self.before)

    def test_unmergeable_pr_is_not_merged(self):
        self.commit(self.upstream, "upstream.txt", "new upstream")
        candidate = self.prepare()
        self.publish(candidate)
        self.sync("land", "--branch", candidate["branch"], "--sha", candidate["sha"],
                  "--base-sha", candidate["base_sha"], ok=False, env_override={"FAKE_MERGEABLE": "false"})
        calls = [json.loads(line) for line in self.log.read_text().splitlines()]
        self.assertEqual([call["method"] for call in calls], ["POST", "GET"])
        self.assertEqual(git(self.fork, "rev-parse", "develop"), self.before)

    def test_head_changed_at_merge_is_rejected_by_github(self):
        self.commit(self.upstream, "upstream.txt", "new upstream")
        candidate = self.prepare()
        self.publish(candidate)
        self.sync("land", "--branch", candidate["branch"], "--sha", candidate["sha"],
                  "--base-sha", candidate["base_sha"], ok=False, env_override={"FAKE_HEAD_AT_MERGE": "0" * 40})
        calls = [json.loads(line) for line in self.log.read_text().splitlines()]
        self.assertEqual(calls[-1]["body"]["sha"], candidate["sha"])
        self.assertEqual(git(self.fork, "rev-parse", "develop"), self.before)

    def test_remote_candidate_change_prevents_pr(self):
        self.commit(self.upstream, "upstream.txt", "new upstream")
        candidate = self.prepare()
        self.publish(candidate)
        self.commit(self.work, "extra.txt", "changed after verification")
        git(self.work, "push", "origin", candidate["branch"])
        self.sync("land", "--branch", candidate["branch"], "--sha", candidate["sha"],
                  "--base-sha", candidate["base_sha"], ok=False)
        self.assertFalse(self.log.exists())
        self.assertEqual(git(self.fork, "rev-parse", "develop"), self.before)

    def test_no_upstream_change_creates_no_candidate(self):
        result = self.prepare()
        self.assertFalse(result["changed"])
        self.assertEqual(git(self.fork, "rev-parse", "develop"), self.before)
        self.assertEqual(git(self.fork, "for-each-ref", "--format=%(refname)", "refs/heads/automation/"), "")

    def test_conflict_does_not_change_remote_develop(self):
        self.commit(self.work, "base.txt", "fork version")
        git(self.work, "push", "origin", "develop")
        before = git(self.fork, "rev-parse", "develop")
        self.commit(self.upstream, "base.txt", "upstream version")
        self.prepare(ok=False)
        self.assertEqual(git(self.fork, "rev-parse", "develop"), before)

    def conflict(self):
        self.commit(self.work, "base.txt", "fork version")
        git(self.work, "push", "origin", "develop")
        self.commit(self.upstream, "base.txt", "upstream version")

    def resolver(self, body):
        script = self.root / "resolver.py"
        script.write_text("from pathlib import Path\n" + body)
        return "python3 " + str(script)

    def install_fork_resolver(self):
        target = self.work / "scripts" / RESOLVER.name
        target.parent.mkdir()
        shutil.copy2(RESOLVER, target)
        git(self.work, "add", str(target))
        git(self.work, "commit", "-m", "Install fork resolver")
        return str(target.relative_to(self.work))

    def instructions_conflict(self, deleted_by_fork=True):
        self.commit(self.upstream, "AGENTS.md", "common instructions")
        git(self.work, "pull", str(self.upstream), "master", "--no-rebase")
        deleted, modified = (self.work, self.upstream) if deleted_by_fork else (self.upstream, self.work)
        git(deleted, "rm", "AGENTS.md")
        git(deleted, "commit", "-m", "Remove repository instructions")
        self.commit(modified, "AGENTS.md", "updated instructions")

    def test_upstream_edits_do_not_restore_deleted_root_instructions(self):
        resolver = self.install_fork_resolver()
        self.instructions_conflict()
        self.commit(self.upstream, "upstream.txt", "new upstream")
        fork_head = git(self.work, "rev-parse", "HEAD")
        upstream_head = git(self.upstream, "rev-parse", "HEAD")

        candidate = self.prepare("--resolver", resolver)

        sha = candidate["sha"]
        self.assertEqual(git(self.work, "rev-list", "--parents", "-n1", sha).split(), [sha, fork_head, upstream_head])
        self.assertEqual(git(self.work, "ls-tree", sha, "--", "AGENTS.md"), "")
        self.assertEqual(git(self.work, "show", sha + ":upstream.txt"), "new upstream")
        self.assertEqual(git(self.work, "status", "--porcelain"), "")

    def test_instruction_conflict_with_other_conflicts_needs_manual_merge(self):
        resolver = self.install_fork_resolver()
        self.instructions_conflict()
        self.conflict()

        self.prepare("--resolver", resolver, ok=False)

        self.assertEqual(git(self.work, "diff", "--name-only", "--diff-filter=U").splitlines(), ["AGENTS.md", "base.txt"])
        self.assertEqual((self.work / "AGENTS.md").read_text(), "updated instructions")

    def test_upstream_deletion_does_not_resolve_modified_fork_instructions(self):
        resolver = self.install_fork_resolver()
        self.instructions_conflict(deleted_by_fork=False)

        self.prepare("--resolver", resolver, ok=False)

        self.assertEqual(git(self.work, "status", "--porcelain"), "UD AGENTS.md")
        self.assertEqual((self.work / "AGENTS.md").read_text(), "updated instructions")

    def test_a_resolved_conflict_becomes_a_candidate(self):
        self.conflict()
        resolver = self.resolver("Path('base.txt').write_text('both versions')\n")
        candidate = self.sync("prepare", "--upstream", str(self.upstream), "--branch", "automation/upstream-test", "--resolver", resolver)
        self.assertTrue(candidate["changed"])
        self.assertEqual(git(self.work, "show", candidate["sha"] + ":base.txt"), "both versions")
        self.assertEqual(git(self.work, "rev-list", "--parents", "-n1", candidate["sha"]).count(" "), 2)

    def test_a_conflicted_file_with_spaces_can_be_resolved(self):
        self.commit(self.upstream, "space name.txt", "common")
        git(self.work, "pull", str(self.upstream), "master", "--no-rebase")
        self.commit(self.work, "space name.txt", "fork version")
        git(self.work, "push", "origin", "develop")
        self.commit(self.upstream, "space name.txt", "upstream version")
        resolver = self.resolver("Path('space name.txt').write_text('both versions')\n")
        candidate = self.sync("prepare", "--upstream", str(self.upstream), "--branch", "automation/upstream-test", "--resolver", resolver)
        self.assertEqual(git(self.work, "show", candidate["sha"] + ":space name.txt"), "both versions")

    def test_a_resolver_that_reports_on_stdout_keeps_the_result_parseable(self):
        self.conflict()
        resolver = self.resolver("Path('base.txt').write_text('both versions')\nprint('regenerated base.txt')\n")
        candidate = self.sync("prepare", "--upstream", str(self.upstream), "--branch", "automation/upstream-test", "--resolver", resolver)
        self.assertTrue(candidate["changed"])

    def test_a_candidate_that_moved_after_preparation_is_not_published(self):
        self.commit(self.upstream, "upstream.txt", "new upstream")
        candidate = self.prepare()
        self.commit(self.work, "extra.txt", "not verified")
        self.publish(candidate, ok=False)
        self.assertEqual(self.remote_candidates(), "")

    def test_a_resolver_that_leaves_markers_is_rejected(self):
        self.conflict()
        before = git(self.fork, "rev-parse", "develop")
        resolver = self.resolver("pass\n")
        self.sync("prepare", "--upstream", str(self.upstream), "--branch", "automation/upstream-test", "--resolver", resolver, ok=False)
        self.assertEqual(git(self.fork, "rev-parse", "develop"), before)
        self.assertEqual(git(self.fork, "for-each-ref", "--format=%(refname)", "refs/heads/automation/"), "")

    def test_a_concurrent_develop_change_is_not_overwritten(self):
        self.commit(self.upstream, "upstream.txt", "new upstream")
        candidate = self.prepare()
        self.publish(candidate)
        git(self.work, "switch", "develop")
        self.commit(self.work, "later.txt", "another task")
        git(self.work, "push", "origin", "develop")
        before = git(self.fork, "rev-parse", "develop")
        self.sync("land", "--branch", candidate["branch"], "--sha", candidate["sha"], "--base-sha", candidate["base_sha"], ok=False)
        self.assertEqual(git(self.fork, "rev-parse", "develop"), before)
        calls = [json.loads(line) for line in self.log.read_text().splitlines()]
        self.assertEqual([call["method"] for call in calls], ["POST", "GET"])

    def test_in_github_actions_a_failure_is_an_error_annotation_with_the_cause(self):
        self.conflict()
        resolver = self.resolver("raise SystemExit(3)\n")
        result = subprocess.run(
            ["python3", str(SCRIPT), "prepare", "--upstream", str(self.upstream), "--branch", "automation/upstream-test", "--resolver", resolver],
            cwd=self.work, text=True, capture_output=True, env={**os.environ, "GITHUB_ACTIONS": "true"})
        self.assertEqual(result.returncode, 1)
        self.assertEqual(result.stdout, "", "stdout carries only the JSON result")
        self.assertIn("::error title=Upstream sync::The conflict resolver failed on merge conflicts in: base.txt", result.stderr)


if __name__ == "__main__":
    unittest.main()
