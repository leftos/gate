---
name: prepare-release
description: Cut and publish a gate release (version, changelog, full suite, reinstall, tag, GitHub release, Linear cut). Use in the gate repo when the last open item of vNext has landed, when a hotfix is ready to cut, or when the owner asks for a release.
---

# Prepare a gate release

A session runs this by itself once `vNext` holds no open issue and nothing is in flight: the owner has approved the cut, the version rule and the publication in advance. Go through the steps in order from the main checkout. A red step stops the cut, is booked Urgent and becomes the next item.

`linear` is the command `~/.claude/docs/plan-operations.md` defines. Every status is read from the gate's verdict, unpiped.

## 1. Ground

1. The main checkout is on `main` with a clean tree, and `git fetch origin` shows nothing on `origin/main` that it lacks.
2. `linear release status gate` shows no open issue in `vNext`. One that is open stops the cut.
3. Choose the version `<v>` from what the release holds (its Done issues, and `git log <last tag>..HEAD`): the next minor when it adds a feature or changes behaviour on purpose, the next patch when it only fixes. The first release is 0.2.0. Say the version and what decided it.

## 2. Version and changelog

1. Set `version` under `[workspace.package]` in `Cargo.toml` to `<v>`, its only home, and let `cargo metadata --format-version 1` bring `Cargo.lock` along.
2. In `CHANGELOG.md`, fold and consolidate the `## Unreleased` section as the `changelog-and-commit` skill says ("iterate mode", "Write the bullets"), check it against the Done issues of `vNext`, and rename it `## <v> - <date>`.
3. Make the Status section of `README.md` true. At the first release, drop "there are no releases yet".
4. Commit these files by name through the gate as `chore: release <v>`.

## 3. Prove and install

On that commit, run the `gate-nextup` profile's "Reinstall" as written: the full suite, then `tools/install.ps1`, `gate push`, `gate check --builder` for each Windows builder, and the smoke check. `gate --version` then says `<v>` and the release commit.

A suite that goes red is fixed on `main` by new commits, and this step runs again on the last one, which is then the commit to tag.

## 4. Publish

1. Push `main` by the `orchestrator` skill's `landing.md`, "Commit and push".
2. Tag the installed commit: `git tag -a v<v> -m "gate <v>"`, then `git push origin v<v>`.
3. Read `~/.claude/docs/github.md`. Write the changelog section without its heading to `.tmp/release-notes-<v>.md`, and read it for anything the public repo must not hold: a builder's host, address or user, a provider's name, a path of this PC.
4. `gh release create v<v> --latest --title "gate <v>" --notes-file .tmp/release-notes-<v>.md`. It carries no files: people install from source with `tools/install.ps1`.

Done when `gh release view v<v>` shows the notes and the tag's commit is the one installed.

## 5. Cut and plan the next one

1. `linear release complete gate --version <v> --sha <tag commit> --repo-root .`, then file any shipped issue it names as left out with `linear release settle`.
2. Take the plan **snapshot**, commit it as `docs: plan snapshot` and push.
3. Run the planning round of the **release** row in `~/.claude/docs/plan-operations.md` with the owner: the goal of the next release, which groups go into it, and where each issue labelled `to-place` goes. End it with `linear release planned gate --repo-root .`.
4. Report one line: the version, its link, the builders that took it and the smoke verdict.

## Hotfix

A hotfix follows "Hotfix" in `~/.claude/docs/plan-operations.md`: the steps above run from the `hotfix/v<v>` branch in a worktree, `linear release complete` takes `--hotfix`, and there is no planning round. This PC and the builders run the latest `main`, so a hotfix is installed here only when `main` cannot be.
