# Releasing

For maintainers: how a release is built, signed and published.

Pushing to `main` (a merge) or pushing a version tag builds and publishes a GitHub Release
([`.github/workflows/release.yml`](../.github/workflows/release.yml)):

```bash
# bump `version` in Cargo.toml first; the tag must match it
git tag v0.2.0
git push origin v0.2.0
```

A push to `main` publishes a rolling release tagged `main-<first 12 characters of the commit>`
with the Cargo.toml `version`, which stays the same between version bumps; `latest.json` includes
the full commit and tag, so the updater offers it to builds of the same version from an earlier
commit. It is a normal (non-prerelease) release, draft while tests and builds run, and once
published becomes `/releases/latest` and deletes older `main-*` releases and tags (best-effort) so
rolling releases don't pile up. A newer push to `main` cancels an older in-progress run; tag
builds aren't cancelled. `workflow_dispatch` on `main` works the same way as a push; any other
ref fails. Pushing a version tag keeps the stable release flow.

The release gets a universal macOS `Kuana.app` (`.dmg` and `.zip`), a Windows installer
(`-setup.exe`, per user, no admin rights; made with Inno Setup from
[`scripts/kuana.iss`](../scripts/kuana.iss)) and `.zip`, and a Linux `.tar.gz`, each for x86_64 and
aarch64 (built on GitHub's Arm runners, `windows-11-arm` and `ubuntu-22.04-arm`), plus `latest.json`
(version, commit, tag, and one archive per platform key, the keys `platform()` in
`src/updater.rs` asks for), which the workflow signs with
[minisign](https://jedisct1.github.io/minisign/) using the `MINISIGN_SECRET_KEY` repository
secret. For this fork the matching public key is in `src/updater.rs`; the secret is set on
`a-buzmakov/kuana-editor` (keep a backup of the generated key pair, e.g. the secret key at
`~/.minisign/kuana-release.key`). Tags with a hyphen (`v0.3.0-beta.1`) become pre-releases, which
the updater skips; rolling `main-*` releases and non-hyphen tags are marked latest.
Before anything is published, the workflow runs the release commit's tests on Linux and Windows
(while the builds are made; macOS is covered by its build and smoke test), and the [smoke test](../.github/workflows/smoke.yml) starts each
platform's build and drives it through its main areas (`scripts/smoke.autopilot`), Linux under
Xvfb with software Vulkan; no Actions artifacts are uploaded (its screenshots and logs stay on
the runner). Besides opening the pickers,
panels and a terminal, it types into a file, saves, closes and reopens it and saves again, and
[`scripts/smoke.sh`](../scripts/smoke.sh) checks the file on disk (with auto-save off, so it's
Save that wrote it). If the tests or the smoke test fail, the release stays a draft, `latest.json`
isn't written and no one is offered the update: when the runner was at fault, re-run the failed
jobs and the release publishes; otherwise delete the draft and the tag, fix it and tag again (for
a rolling release, delete the draft and tag or just push the fix to `main`; the next published
rolling release cleans up older `main-*` releases). A platform whose build failed isn't
smoke-tested and is left out of the release.
Run the smoke test by hand for any published tag from Actions → Smoke test.
The binaries are built with Cargo.toml's `dist` profile (thin LTO and one codegen unit, as Zed's
releases), which takes longer than `cargo build --release`; to try one locally,
`cargo build --profile dist` puts it in `target/dist/`. Its line tables for backtraces go to a file
beside the binary (`kuana.dSYM`, `kuana.dwp`, `kuana.pdb`), which the releases don't include.
The release notes come from [git-cliff](https://git-cliff.org) ([`cliff.toml`](../cliff.toml)):
every commit and pull request since the previous tag, each change once (a pull request is one
line, however it was merged), with authors @mentioned and first-time contributors listed.

### Homebrew cask

Once a release is published, the workflow's `homebrew` job copies
[`scripts/kuana.rb`](../scripts/kuana.rb) into
[berkayakin/homebrew-tap](https://github.com/berkayakin/homebrew-tap) as `Casks/kuana.rb`, with the
release's version and the SHA-256 of its macOS `.zip`, and pushes it. Change the cask in
`scripts/kuana.rb`, not in the tap. It needs the `HOMEBREW_TAP_TOKEN` repository secret: a
fine-grained token with read and write access to the tap's contents only. Without it, or for a
pre-release, a rolling `main-*` release, or a release without a macOS build, the cask stays as it
was. Once releases are notarized, remove the cask's Gatekeeper `caveats`.

### Signing the macOS app

The workflow signs `Kuana.app` and the `.dmg` with a Developer ID and has Apple notarize them as
soon as these repository secrets exist (Settings → Secrets and variables → Actions). It needs
an [Apple Developer Program](https://developer.apple.com/programs/) membership.

1. **Certificate:** in Xcode → Settings → Accounts → Manage Certificates, add a **Developer ID
   Application** certificate. In Keychain Access → My Certificates, export it (with its private
   key) as a `.p12` with a password.
   - `MACOS_CERTIFICATE`: the file as base64, `base64 -i Certificates.p12 | pbcopy`
   - `MACOS_CERTIFICATE_PASSWORD`: the export password
2. **Notarization key:** in [App Store Connect](https://appstoreconnect.apple.com) → Users and
   Access → Integrations → App Store Connect API, generate a team key with the Developer role and
   download `AuthKey_….p8` (possible only once).
   - `APPLE_API_KEY`: the `.p8` file's text, `pbcopy < AuthKey_….p8`
   - `APPLE_API_KEY_ID`: the key's ID
   - `APPLE_API_ISSUER`: the Issuer ID shown above the keys

With only the certificate, releases are signed but not notarized, which macOS still blocks.
Notarizing adds a few minutes per release; a rejection fails the macOS build with Apple's log
([`scripts/notarize.sh`](../scripts/notarize.sh)).
