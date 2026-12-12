# Personal herdr-core fork

This fork follows `herdrdev/herdr-core` and adds process-instance and foreground membership observations for Herdr App. Those observations let the App validate a folder report through shell wrappers without accepting a reused PID. They require a new core and holder; recreate terminals opened before the update.

A program that turns on focus reports (DEC mode 1004) gets the current focus at once, also when they are on already, not only at the next change. It counts as focused while any typing viewer is focused: it hears it is unfocused only when the last focused viewer loses focus or leaves. The core takes a new viewer for unfocused, so a viewer whose window has focus must send FOCUS 1 after attaching: the fork's Herdr App and `hc attach` do. With upstream Herdr App, a program in a pane that opened focused is told it is unfocused until the pane loses and regains focus.

A kept terminal can carry a recovery command: `hc keep <t> -- <argv>`, or `terminal.keep` with `recover: [...]`. The command is a durable recovery record (`recovery` on the terminal: `command`, `folder`, `env`, `revision`, plus the state of the attempts; `terminal.keep` with `recovery` and `expect_revision` for compare-and-set; hello feature `recovery_record`). After the terminal's program is lost to a reboot, a Core crash, a stopped core or a lost holder, the core runs that command again in place of the recovery shell, in the record's folder (else the last folder) with the program's environment plus `recovery.env`. The core stores the argv without reading it and never consumes it: starting it changes nothing, and it never starts a shell by itself while the record is set. A relaunch that fails or dies before it was stable (30 s) is retried at 1.5 s doubling to 60 s with no attempt limit, with the error on the record, in the `recovery.failed` event and on the screen. `hc keep <t> --no-recover` (`recover: []`) forgets it; `--off` forgets it too, and so does a kill or the program's own exit after it ran stable. Ordinary exits and kills stay final and never run it. Herdr App's Pi extension sets it to reopen the Pi session the terminal shows, so Pi agents come back after a reboot instead of bare shells. The feature is ported from gab-25's prototype (`gab-25/herdr-core`, branch `feat/recover-command`). An explicit recovery command takes precedence over upstream's OSC 7577 resume report after a loss. Deliberate sleep and wake use the explicit command; an OSC 7577 report alone does not make a terminal eligible for sleep.

## Isolated test environments

On Windows, set `HC_NO_REGISTRY_ENV=1` in the Core's environment to make new programs inherit the Core's environment instead of refreshing it from the user registry. Any non-empty value other than `0` enables this test-isolation switch; unset, empty and `0` retain the normal refresh. An implicitly started Core retains the switch, but its own startup environment is still rebuilt normally. Set the desired environment on an explicitly started Core when tests require exact scratch paths. The switch has no effect on Linux or macOS.

## Releases

The fork builds Windows and Linux x86_64 on GitHub. Linux builds target glibc 2.35 or later. The workflow waits for successful core CI on the exact release commit before creating a GitHub Release. Windows binaries are unsigned. Each archive has a SHA-256 checksum asset. GitHub and HTTPS are trusted for both the archive and checksum; the checksum is not an independent signature. The personal fork does not publish macOS builds.

On Linux (including WSL), run `hc update` to update an existing fork install without stopping its terminals.

Install or update on Windows:

```powershell
powershell -c "irm https://github.com/alexshpunt/herdr-core/releases/latest/download/fork-install.ps1 | iex"
```

The installer pins the checksum and archive to the same release. It stages and checks the binary before updating; an unchanged binary is not replaced. An update uses the installed core's `update --from`, preserving running terminals. `HC_INSTALL_DIR` sets a custom install directory; with that override the installer does not modify the user PATH. `HC_FORK_RELEASE_BASE` selects a pinned release mirror for testing.

`hc update` uses the fork's releases, not upstream. Each build has a version such as `0.1.21-fork.18.2`; its run and attempt number distinguish builds made from the same upstream version. The latest manifest names the archive at one immutable release tag. `HERDR_RELEASES_URL` remains available for test mirrors using the upstream manifest layout.

## Roll back persistent state

Before running a previous core build, stop the current core cleanly with `hc server stop` and wait for it to exit. A clean stop folds terminal facts (such as turns and news), labels, and document changes into the files the previous build understands. A stop also ends the session's running programs. After a crash or force kill, start the current build first so it can recover the separate updates, then stop it cleanly before downgrading. If the stop logs a registry flush or document checkpoint error, resolve the storage problem and repeat the stop with the current build before downgrading.

## Promotion

All work and hotfixes land in `develop`. After the pi-agent-skills runner (`native-check` with `fetch-build`) runs a check from herdr-app `master` `tools/stand` using the `windows-build` artifact for a specific `develop` commit and passes, the project's manager agent promotes that exact checked SHA with `git push origin <checked-sha>:master`. This must be a fast-forward, never a merge or squash. Nothing else moves `master`; selecting only the checked SHA is a documented procedure, not an automated enforcement. The master push starts the fork release workflow. There are no hotfix or release branches.

The `master: protect history` ruleset forbids deletion and non-fast-forward pushes and requires the GitHub Actions `ci-ok` check on the pushed SHA, without bypass. `master: restricted updates` restricts updates, with a bypass only for the `alexshpunt-clanker` GitHub App used by the manager for promotion. `master` does not require linear history: `develop` includes upstream and PR merge commits, so that rule would reject a fast-forward to the checked SHA. The `develop PR only` ruleset forbids deletion and non-fast-forward pushes, requires PRs and requires `ci-ok` to pass; it does not require the branch to be up to date. Only the repository administrator can bypass it, not the App used by agents. In an emergency, the manager can temporarily disable the rule for one merge, restore it, and record the exception in the task.

## Upstream synchronization

`fork-sync-upstream.yml` runs daily at 04:43 UTC and can be started manually on `develop`. It prepares an upstream `master` merge on an `automation/upstream-*` branch, runs core CI on the exact candidate SHA, then opens and merges a PR into `develop` if its head and the base remain unchanged. The PR merge creates a merge commit; the resulting `develop` commit runs its own CI and branch builds. It never pushes to `master` or force-pushes.

If upstream modifies the root `AGENTS.md` that the fork deleted, `scripts/fork-resolve-conflicts` keeps it deleted. If both sides extend `schema/hc.openrpc.json`, the resolver regenerates it from the merged code (`HC_UPDATE_SCHEMA=1` on the m0 schema test). Any other conflict stops the run and lists the conflicted files; the scheduled workflow runs no paid model. Resolve those conflicts by hand on a branch and review them through a PR.

Candidate pushes and PR merges use the `FORK_SYNC_TOKEN` repository secret: a fine-grained personal access token of the owner, limited to this repository and `alexshpunt/herdr-app`, with Contents, Workflows, Actions and Pull requests write access and no expiration. The default `GITHUB_TOKEN` cannot push upstream commits that change `.github/workflows`. The candidate preparation job never holds the token: it hands the candidate to a fresh job as a git bundle.

When the merge, CI or a push fails, the run fails and `master` stays unchanged. A candidate PR can remain open for inspection if `develop` moved. The webhook receiver of agent-infrastructure on pi-vps alerts the owner: an email, the Linear issue "Upstream sync of alexshpunt/herdr-core is failing" (opened, or commented while it is open) and a row in the GitHub Inbox of herdr-app-plugins. It matches the workflow by the word "upstream" in its name, so keep that word when renaming it, and it reads the cause from the failed steps' `::error::` annotations, which `scripts/fork-sync.py` prints. The repository needs no secret for alerts. Close the issue once a hand merge lands. Enable GitHub Actions for the fork. Disable the inherited upstream `release.yml` in this fork; it uses upstream signing and storage infrastructure, not the fork release path.

Windows CI and the fork release run on `windows-2022`: on the `windows-2025` image with Visual Studio 2026, MSVC 14.52's STL rejects the clang in zig 0.16 (STL1000) when ghostty builds simdutf.
