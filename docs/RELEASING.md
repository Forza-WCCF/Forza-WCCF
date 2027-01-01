# Versions and test builds

## Version numbers

- The release number is the git tag (`v<number>`, [semver](https://semver.org)); no commit on `main` bumps it. `cargo
  xtask` reads it with `git describe` and sets `FORZA_VERSION` for the build: the edition ZIPs (`version.txt`,
  `kit-<number>`), the file names and the three crates that show it to players (`launcher`, `wccf-installer`,
  `forza-panel`: their version information and `env!("FORZA_VERSION")`, from `crates/launcher/version_rc.rs`) carry it.
  The commit tagged `v0.6.1` builds `0.6.1`; a later commit builds `0.6.2-dev` (the next patch, so the Launcher offers
  the next release, never the one the build came from), and `cargo xtask package` stamps the commit on it,
  `0.6.2-dev+<short sha>`, for the ZIP it names and ships; a clone without tags builds `0.0.0-dev`, `0.0.0-dev+<short
  sha>` when packaged. An ordinary build leaves the commit id out so its version string does not change with every
  commit (cargo would relink Launcher, the panel and the installer after each one). A non-empty `FORZA_VERSION` in the
  environment wins over `git describe` and must be semver (`0.7.0`); the [candidate](#release-candidate) build sets it
  from the dispatch input `version`.
- `[workspace.package] version` in `Cargo.toml` serves a plain `cargo build`, which has no `FORZA_VERSION`. The release
  cut sets it, and the matching `Cargo.lock` entries, to the release number in the one `chore(release): <ver>` commit on
  `next`, so a local build of a candidate shows the release number instead of a stale one. It goes in with the rest of
  the cut and never as a second commit: the candidate build compiles it once. `main` carries the last release's number.
- Every other crate has its own `version` in its `Cargo.toml`, embedded in its programs' version information. Bump a
  crate's own version (patch for a fix, minor for a feature) in the PR that changes it, if at all; never bump an unchanged
  crate (`git diff --stat v<last> -- <crate dir> native/common`): an unchanged helper program (FPR_Emu.exe,
  logowin.exe, wccfnet.dll, forza-server.exe) then rebuilds byte-identical, and the hash an antivirus once judged
  stays the same.
  FPR_Emu.exe is 277 KB (2026-10-31): its icon is `assets/logo/forza-wccf-small.ico` (16-48 px), not the 122 KB
  `forza-wccf.ico`. Two local builds, also in separate target folders, give one hash. The bytes follow the toolset: a
  local MSVC 14.44 build and a CI 14.51 build of the same commit differ by about 2.8 KB. Putting 14.44 in front of
  cargo does **not** give the local bytes: a run with `vcvarsall -vcvars_ver=14.44` produced a `FPR_Emu.exe`
  byte-identical to the 14.51 one (`FlsAlloc` CRT imports and all, 2026-11-01, `E:\wccf\wccf-builds\av-bisect-20261101\`),
  because rustc takes the CRT's lib directories from its own detection of the newest MSVC, not from PATH. A hash
  recorded here therefore still differs between a build PC and the runner, so `editions/2017-18/fpr_emu.sha256` freezes
  the published file instead of comparing builds (see "Antivirus verdicts").
- 1.0.0 is Release 1, the first full release: 2017-18 only (2010-11 gets its own first release later). Its online is
  the arcades, room codes, LAN and the hourly cup; the VS ROOMS tab stays hidden (`VS_LOBBY = false`,
  `crates/forza-ui/src/lobby.rs`). Its gates: the two-PC lines of #314 and a one-PC guarded batch. The 4-player
  arcade, the M3 NAT soak and #317 come after 1.0.0.
- 0.x builds were alphas (GitHub pre-releases). The count restarted from 7.0.0 at **0.2.0**, because the installer
  already published `v0.1.0` and `v0.1.1`.
- Each release with new features or a batch of fixes raises the minor number (1.1.0, 1.2.0, …). A rebuild of a
  published release that only fixes it raises the patch number (1.0.1). A version with a pre-release part (`1.1.0-rc.1`,
  a test build `0.9.0-cat.1`) is a GitHub pre-release.
- `cargo xtask package 2017-18` on the commit tagged `v0.2.0` writes `Forza-WCCF-2017-18-0.2.0.zip` with `version.txt` =
  `kit-0.2.0`. `--name` changes only the file name.
- A change of the `forza` or `forza-ui` version also changes its entry in `crates/installer/THIRD-PARTY-LICENSES.json`;
  `cargo xtask check` fails until they match.

## Releases for players

- 2017-18 only, as a GitHub **release** of this repository with the ZIP and the installer (a **pre-release** when the
  version has a pre-release part).
- Before publishing: the [stability gate](#stability-gate) passes on the [candidate](#release-candidate) that gets
  tagged, and a maintainer approves the tag and the upload. Whether someone plays the candidate first is decided per
  release (0.7.0 shipped unplayed).
- Release notes in English, Italian and Japanese, only in the GitHub release body (no CHANGES.txt in the ZIP), under the
  headings `## English`, `## Italiano` and `## 日本語`: what changed, known bugs, and how to report one
  (SAVE LOGS in the panel, then attach the file to a GitHub issue). The Launcher's UPDATE tab shows the section in the
  player's language (English when there is none), up to the `SHA-256 sums` line, as plain text with VIEW ON GITHUB.
- Player feedback: GitHub issues, in English, Italian or Japanese.

## Test builds of a held feature

A feature held off `main` (a stack of PRs labelled `hold`) can go to testers as its own build, cut like a
[candidate](#release-candidate) but never merged:

- Branch `<name>/test` (e.g. `cat/test`) = the tip of the stack's top branch plus the one `chore(release): <ver>`
  commit. It is force-pushed at each cut and never worked on.
- Version: one minor above the newest release on `main`, with a pre-release part: `0.9.0-cat.1`, then `cat.2`, ... per
  re-cut. Dispatch `gh workflow run release.yml --ref cat/test -f version=0.9.0-cat.1`, run the per-file antivirus
  check, then sign the tag `v0.9.0-cat.1` on that sha and publish it as a GitHub pre-release.
- The tag check in `release.yml` accepts a pre-release part. The Launcher's UPDATE lists a test tag, marked as a test
  build; a kit on a release never sees it as newer, a kit on a test build of the same series (`cat`) is told of the
  next cut and of the release. Testers pick the first cut there. The installer skips test tags.
- Flow: cut -> testers pick the test version in UPDATE -> a fix lands on its stack branch, the stack is rebased and cut
  again (`cat.N+1`; never commit onto the test branch) -> a server fix goes through a tester branch on the server ->
  after the test week: tuning, then the stack merges to `main` in stack order once its `hold` comes off; the test branch
  is deleted, its tags stay.
- One maintainer approval covers all re-cuts of one test week.
- There is no release PR: steps 2 and 5 of the candidate flow are skipped, and the test sha never reaches `main`.

## Release candidate

A release ships the bytes CI built for its candidate, never a local package.

User-facing PRs merge to `main` after green CI and a review with no open blocker or major; there are no release
picks. A PR labelled `hold` waits (an unfinished feature); a change the maintainers reject after playing it is
reverted on `main` (`git revert -m 1 <merge>`). Server code of an unreleased client feature merges only when it keeps
working with released clients (CI and the loopback server test); otherwise it is held.

1. `next` = a `main` sha the maintainers name plus the one `chore(release): <ver>` commit that sets the version
   ([Version numbers](#version-numbers)): `git switch -C next <sha>`, then that commit. The candidate is that fixed
   sha: `main` keeps taking PRs while it is out, and a fix for the candidate merges to `main` first and is then
   cherry-picked onto `next` (`git cherry-pick -x`), or `next` is cut again from a newer `main` sha. A re-cut
   force-pushes `next`. The release merge deletes the remote branch (delete-branch-on-merge), so right after it `next`
   is reset to `origin/main` and pushed again (no approval needed: it is not `main`).
   A [test build of a held feature](#test-builds-of-a-held-feature) takes a branch tip instead of a `main` sha: it has
   no release PR and its sha never reaches `main`.
2. Push it and open one draft PR `next` -> `main`, titled `chore(release): <x.y.z>`; a re-cut updates that PR. While it
   is a draft only `ci-ok` runs there, and fails on purpose (`ci.yml` skips the other jobs; the candidate build is the
   dispatch below): the long jobs start when it is marked ready, after the play test (step 5).
   Every push to `next` runs the `next` workflow (`next.yml`, a few minutes): `cargo check` of both release targets,
   so a compile break fails there instead of in the candidate build. Dispatch after it passes.
3. Dispatch the candidate: `gh workflow run release.yml --ref next -f version=<x.y.z>`. The build runs with
   `FORZA_VERSION=<x.y.z>` (semver; it wins over `git describe`), the file-name check expects that version, and the
   job summary names the commit, the run and the SHA-256 sums. A dispatch never publishes. `dist` is kept 14 days:
   the tag must come within that time, or the commit is dispatched again and that new build is the one played and
   tagged.
   When only the installer fails the antivirus check, add `-f installer=false`: the release then ships the 2017-18 ZIP
   and its `.sha256`, LICENSE and THIRD-PARTY-LICENSES.json. The newest published installer downloads the newest signed
   package, so link that older release in the notes.
4. The [stability gate](#stability-gate) runs on that candidate. A fix merges to `main`, then is cherry-picked onto
   `next` (or `next` is cut again, step 1) and dispatched again.
5. Mark the `chore(release)` PR ready (`gh pr ready <n> -R Forza-WCCF/Forza-WCCF`), which starts its CI, and wait for
   it to be green: find the `ci.yml` run started after `gh pr ready` (`gh run list -R Forza-WCCF/Forza-WCCF -w ci.yml
   -b next -e pull_request -L 1`) and wait on it (`timeout 1500 gh run watch <id> -R Forza-WCCF/Forza-WCCF --exit-status --interval 30`), then
   confirm `gh pr checks <n> -R Forza-WCCF/Forza-WCCF` shows `ci-ok` passing. `gh pr checks --watch` can exit on the
   draft's stale red `ci-ok`, so it is not the wait. Then merge it with a merge
   commit, never squash or rebase, so the candidate sha stays an ancestor of `main`.
   A test cut skips this step: its sha is never an ancestor of `main`.
6. Sign the tag on the candidate sha, not on the merge commit: `git tag -s v<x.y.z> -m "..." <candidate sha>`.
   Pushing the tag prints `Cannot create ref ... restricted` (the tag ruleset), yet the admin bypass creates it:
   confirm with `gh api repos/Forza-WCCF/Forza-WCCF/git/ref/tags/v<x.y.z>`.
7. The tag push runs the Release workflow again, which builds nothing: job `candidate` takes the files of the
   candidate, the newest dispatch on the tagged commit whose build job succeeded and whose files carry `<x.y.z>` (its
   VirusTotal job may still be running or have failed). It checks them against that run's `SHA256SUMS.txt` and the
   version, then VirusTotal judges them again and `publish` makes the draft, whose notes name candidate run N. The
   whole run takes about 3 minutes. No candidate, an expired `dist` or a failed check fails job `candidate` within a
   minute with the reason, before any draft.
8. `publish` uploads the release assets, titled `Forza-WCCF <x.y.z> (2017-18)` (a version with a pre-release part:
   `(alpha, 2017-18)` and the pre-release flag): the candidate's `dist` without
   `CHANGELOG.md` (the release notes are the changelog), with a `SHA256SUMS.txt` of exactly those files. It then
   compares GitHub's digest of every asset with the candidate's files and fails on any difference (`digest check ok`
   in the log and the job summary). An existing release for the tag fails the job before the upload: delete the old
   draft, then re-run it. The maintainer then replaces the draft's notes (`gh release edit v<x.y.z> --notes-file`). A
   file the local Defender scan flags comes off with `gh release delete-asset` together with the asset that contains
   it (the installer EXE and the installer ZIP; a program in the 2017-18 ZIP takes that ZIP and its `.sha256`).
   `SHA256SUMS.txt` and `SHA256SUMS.txt.minisig` stay as published, the deleted files' lines included: the list is
   signed and the secret key exists only in the job, so an edited list fails every Launcher's and installer's check.
   Never edit or re-upload them by hand.

## Stability gate

CI is the gate, on the candidate:

- the candidate dispatch: build and VirusTotal (Microsoft finds nothing); the reproducibility job runs alongside and is
  informational, since it only lists the PE files that differ from the last release and a source change is a good
  reason;
- the PR CI on the `chore(release)` PR, which runs once it is marked ready (it is a draft before the play test, where
  `ci-ok` fails on purpose);
- the per-file antivirus check on the candidate's files ([Antivirus verdicts](#antivirus-verdicts)): a local
  Defender scan of every `.exe` and `.dll` in the ZIP plus the installer, and a VirusTotal lookup of each; Microsoft
  must find nothing in any of them. The workflow's VirusTotal job scans only the three packages.

Optional, chosen per release:

- the full `cargo xtask check` on the candidate sha, recommended when someone plays the candidate or when release
  tooling (`xtask`, `release.yml`) changed;
- a play test of the candidate's `dist`, and a soak run through the guard ([SAFETY.md](SAFETY.md)): at least three
  matches back to back, RESTART NOW once, a card in and out, online and offline, and a quit, with no crash snapshot,
  no hang, nothing left running and the routes unchanged. The logs are read for warnings, not only for the pass lines.

Crash snapshots and problem reports stay on, so a crash in a player's hands is seen.

## Antivirus verdicts

Microsoft's engine, the one players' Defender runs, decides a release: the VirusTotal job in `release.yml` fails on a
Microsoft hit and no other engine stops it (`av-bisect-20261101/RESULTS.md`). The verdict is not stable, but it is
mostly one-sided: 0.6.0's `FPR_Emu.exe` (sha256 `2cd8bf99…`) has been flagged on every scan but one on 2026-11-01 —
four on VirusTotal including two byte-changed copies, and five of six on a Windows PC, with one clean reading in
between (`av-oracle-20261101/`). Treat a build of it as flagged until a scan of *that file* says otherwise, and never
as clean because an earlier scan did. What helps:

- a Microsoft hit gets one fresh analysis before it stops the release, as the workflow does now: re-scan rather than
  rebuild, and never change bytes just to change a hash (two byte-patched copies of a flagged file stayed flagged);
- `FPR_Emu.exe` is frozen: `editions/2017-18/fpr_emu.sha256` holds the sha256, tag and commit of the last release's
  file, and `cargo xtask package 2017-18` ships that file (downloaded from the release ZIP, checked against the hash)
  while `native/programs` and `native/common` (and the icon they embed) are unchanged since the commit. A change there
  builds fresh and says why. A `pin` as the fourth field keeps the release's file anyway: the package ships it and the
  log lists the sources that changed, which is what holds the file while the antivirus verdict is unfixed. An offline
  build ships a fresh build and says why. After a release that changed `FPR_Emu.exe`, put its new hash, tag and commit
  in the file. The reproducibility jobs see the frozen file, so they no longer test that `FPR_Emu.exe` builds the same
  twice;
- `overlay/forza_panel.dll` is pinned the same way to 1.0.1's file (`editions/2017-18/forza_panel.sha256`): Microsoft
  flagged fresh 1.0.2 builds. Two rules are stricter: a change under `crates/panel` refuses the pin, and a release build
  (any version without `-dev`) that cannot ship the pinned file fails. A local build warns and ships a fresh panel. The
  next panel change removes the word `pin` and measures the new file; after that release, record its hash, tag and commit;
- a program whose sources did not change keeps its bytes; do not rebuild it for a release, and do not change a
  program's bytes hoping the verdict clears: it is one engine's opinion of those bytes, measured to stay put;
- the per-file scan of the candidate's bytes is the gate, and one clean scan never clears a file for good: the
  verdict flips both ways, so the scan runs on the files that ship, before tagging and again before uploading. Scan a
  copy, not the file: real-time protection deletes the sample about 30 s after the scan. `MpCmdRun` exits 2 both for
  a detection and for a missing file, so read `Scanning <path> found N threats` and the `Threat` lines;
- the local scan is the only read of the cloud verdict: VirusTotal's Microsoft engine said "undetected" for the
  0.6.2 ZIP on 2026-11-02 while the local engine (signatures 1.463.94.0) flagged `Launcher.exe` **and**
  `overlay/forza_panel.dll` in it as `Trojan:Win32/Wacatac.C!ml`, and acted on a maintainer's install while a game
  ran. The 0.6.1 files of both were clean in the same session. Update the signatures, scan the unzipped files
  (`tooling/av-scan/scan.ps1`, kept outside this repository: one fresh copy per file, phase-3 `MpCmdRun`,
  `-DisableRemediation`), and read it file by file: the two big files are what moves, the five small programs have
  stayed clean;
- a flagged file of ours is rebuilt for size, not for a new hash: `[profile.release.package.…] opt-level = "z"` with
  `codegen-units = 1` took 0.6.0's `FPR_Emu.exe` off the list (#134, `av-oracle-20261101/`), and an `opt-level = "z"`
  override covers `launcher` and `forza-panel` since 0.6.2 and `wccf-installer` since 0.6.3, each with its own
  measured codegen-units (`Cargo.toml`: `launcher` 4, `forza-panel` 1). Fresh bytes of a flagged file stayed flagged
  (the 0.6.0 bisect), so the shape is the only lever measured to work;
- the release builds pin MSVC with `VCToolsVersion: 14.44.35207` (`release.yml` jobs `build` and `installer`): a new
  runner image's newest toolset reshapes every C and CRT-bearing file (14.52 made 0.7.5's `Launcher.exe` read
  `Wacatac.B!ml`); check `COMPILER=msvc-1944` in `strings Launcher.exe`, and when the image drops 14.44, measure the
  next toolset on a runner dispatch before moving the pin.

Obfuscation and packing raise the verdict instead of lowering it (Microsoft says so outright), and signing without a
paid certificate leaves `!ml` verdicts untouched: `E:\wccf\wccf-builds\codesign-20261101\OPTIONS.md`.

## In-app UPDATE

The Launcher's UPDATE (both editions) reads this repository's releases from the GitHub API
(`UPDATE_URL`, `crates/launcher/src/release.rs`; `WCCF_UPDATE_URL` points it at a self-hosted list).

- A release is offered to an edition only with an asset named `Forza-WCCF-<edition>-<version>.zip`, `<version>` being
  the tag without its `v` (`v0.4.0` -> `Forza-WCCF-2017-18-0.4.0.zip`). The installer's ZIP is never taken.
- Versions compare as semver against `version.txt` (`kit-0.3.0`). A tag with a pre-release part (`v0.4.0-rc.1`) is a
  test build: listed, announced and marked newer only to a kit on a test build of the same series (`rc`). GitHub's
  pre-release flag does not count, so the 0.x alphas were offered too.
- The ZIP must match its line in the release's `SHA256SUMS.txt`, and that list must carry the release key's signature
  (`SHA256SUMS.txt.minisig`, below); without it, or on a mismatch, UPDATE changes nothing and the log says why. Releases
  from before signed updates (0.7.x) are still listed but refused. The installer's package download checks the same.
- `UPDATE_URL` and `WCCF_UPDATE_URL` must be `https://` (a mirror too), and curl follows no redirect to anything else.
- An update a crash or power loss cut off during its copy (`data\update\old` left over, kit files not as `files.sha256`
  lists them) shows as the UPDATE note "Run UPDATE again" at the next start.
- A release whose game files need the installer again: put `<!-- needs-installer -->` in the release notes. UPDATE then
  copies nothing and opens the release page.
- The release list brings each release's notes. The notes of the installed version and of the newest release are kept
  once per version in `data\release-notes\<version>.md`; UPDATE shows the kept copy when GitHub does not answer.
- The Launcher checks at most once a day at start (`data\update-check.txt`) and every time the UPDATE page opens.
- A newer release shows a notice (a test build only to a kit on a test build of the same series): a line at the top of
  the main page and the tag on the UPDATE entry. It stays (`data\update-available.txt`, kept across restarts while the release is still newer) until the
  player opens UPDATE or updates. Nothing installs by itself.

### Signed SHA256SUMS.txt

Job publish in `release.yml` signs the `SHA256SUMS.txt` players get with minisign and uploads `SHA256SUMS.txt.minisig`
beside it, on every tag (test cuts and `-rc` included). The secret key is the repository secret `MINISIGN_SECRET_KEY`
(a minisign secret key file without a password); its public half is `crates/forza/src/update-key.pub`, built into the
Launcher and the installer (`forza::release::UPDATE_KEY`). The signature's trusted comment is
`Forza-WCCF <tag> SHA256SUMS.txt`: both refuse a list signed for another tag. The job stops when the secret is missing or its signature
does not check with that file, so no release ships with a key its own Launcher refuses. A new key: generate it with
`minisign -G -W`, replace the secret and `update-key.pub` together; kits built with the old key can no longer update
by UPDATE and need the installer.
