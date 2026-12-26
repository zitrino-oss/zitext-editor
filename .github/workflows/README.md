# GitHub Actions Release Workflow

The release workflow (`release.yml`) automatically builds ZITEXT Editor for macOS, Windows, and Linux, signs the installers, uploads them to Cloudflare R2, and creates the GitHub Release.

## Features

✅ **Multi-platform builds:**
- macOS (Intel x64 + Apple Silicon arm64)
- Windows (x64)
- Linux (x64 AppImage + .deb)

✅ **Code signing:**
- macOS: Full code signing and notarization (required — build fails without secrets)
- Windows: Authenticode signature (required). The certificate is self-signed, so Windows still shows a SmartScreen or "Unknown publisher" warning
- Linux: Detached GPG signatures (required)

✅ **Build provenance:**
- A signed statement on GitHub that this workflow produced the installers
- Nothing is published before the statement exists
- Users can check a download, wherever it came from, with the [GitHub CLI](https://cli.github.com/) (2.68 or newer):
  `gh attestation verify ZITEXT-x.y.z-platform.dmg --repo zitrino-oss/zitext-editor --signer-workflow zitrino-oss/zitext-editor/.github/workflows/release.yml --source-ref refs/tags/vx.y.z`

✅ **SHA256 checksums:**
- A `.sha256` sidecar is generated alongside every installer
- Checksums are uploaded to R2 and attached to the GitHub Release
- Users can verify downloads with: `shasum -a 256 --check ZITEXT-x.y.z-platform.dmg.sha256`

✅ **Automated deployment:**
- Uploads all binaries and checksums to Cloudflare R2 bucket
- Organizes files in version folders (e.g., `v1.1.0/`)
- Sets public-read permissions for downloads

## How to trigger

Production releases originate only from immutable version tags. The tag must
match `package.json`, `package-lock.json`, `Cargo.toml`, `Cargo.lock`, and
`tauri.conf.json`, and `CHANGELOG.md` needs a section for the version.

The tagged commit must be on `main`, and CI must have passed for exactly that
commit, in a run on `main` or on the tag. If CI is still running, the release
waits for it.

1. If the release workflow, its scripts, or the Tauri version changed since the
   last release, run **Actions → Release rehearsal** on `main` first. It builds
   and packages everything on the real runners with throwaway signing keys and
   publishes nothing.
2. Tag the commit on `main`:

   ```bash
   git tag v1.1.0
   git push origin v1.1.0
   ```

### If CI has no result for the commit

CI doesn't start by itself for a merge that GitHub completed through auto-merge,
such as a Dependabot PR. The release then stops after a few minutes, before it
uses any secret. Run CI on the tag, wait until it passes, and choose **Re-run
failed jobs** on the release:

```bash
gh workflow run ci.yml --ref v1.1.0
```

## How it works

| Job | What it does | Secrets |
|---|---|---|
| `verify-commit` | Commit is on `main` and passed CI | none |
| `dependency-audit` | `npm audit` and `cargo audit` | none |
| `audit` | Versions match, secrets exist, version is newer than the published one | all |
| `build` | Builds the unsigned installers (`build-installers.yml`) | none |
| `sign-macos` | Signs the app, creates the disk image, notarizes it | Apple |
| `sign-windows` | Signs the installers | Windows certificate |
| `sign-linux` | Creates the GPG signatures | GPG |
| `attest` | Publishes the build provenance | none |
| `publish-downloads` | Uploads to R2, then updates `latest.json` | R2 |
| `publish-github-release` | Creates the GitHub Release | none (`contents: write`) |

The build runs code from many npm and Cargo packages, so it gets no secrets. Keep
it that way: no `npm ci`, `cargo`, or third-party action in a job that has a
secret or a write permission. Jobs pass on the SHA-256 of their files as job
outputs, and the next job refuses files that don't match.

This keeps the signing keys away from dependencies. It can't detect a dependency
that changes the app itself during the build. The dependency audits, the
lockfiles, and the Dependabot cooldown are there for that.

### Scripts

| Script (`scripts/`) | Purpose |
|---|---|
| `verify-release-commit.mjs` | Finds the CI result of a commit |
| `verify-release-version.mjs` | Compares the version numbers |
| `linux-bundle-tools.sh` | Provides the AppImage tools, with verified checksums |
| `package-macos.sh` | Signs the app and creates the disk image like `tauri build` does |
| `sign-windows.ps1`, `sign-linux.sh` | Sign the installers |
| `release-files.sh` | Passes files from job to job, writes the `.sha256` files |
| `setup-rclone.sh` | Installs rclone, with a verified checksum, and configures R2 |
| `publish-downloads.sh` | Uploads the release to R2, then updates `latest.json` |

### Pinned AppImage tools

Tauri downloads the tools for the AppImage without verifying them, so
`linux-bundle-tools.sh` provides checked copies and stops Tauri from downloading
others from GitHub. Downloads that the tools start themselves are not blocked, so
the build also checks that the AppImage starts with the pinned runtime. CI fails
when a new Tauri version no longer expects these tools. The script explains how
to review and update them.

## Required GitHub Secrets

Make sure all these secrets are configured in your repository:

### Apple Signing & Notarization
- `APPLE_CERTIFICATE` - Base64-encoded .p12 certificate
- `APPLE_CERTIFICATE_PASSWORD` - Password for .p12 file
- `APPLE_ID` - Your Apple ID email
- `APPLE_TEAM_ID` - 10-character team ID
- `APPLE_APP_SPECIFIC_PASSWORD` - App-specific password for notarization
- `APPLE_SIGNING_IDENTITY` - Optional. Without it, the Developer ID identity in the certificate is used

### Windows signing
- `WINDOWS_CERTIFICATE` - Base64-encoded .pfx certificate
- `WINDOWS_CERTIFICATE_PASSWORD` - Password for .pfx file

### Linux signing
- `GPG_PRIVATE_KEY` - Armored private key used for detached signatures
- `GPG_PASSPHRASE` - Private-key passphrase

### Cloudflare R2
- `R2_ACCOUNT_ID` - Cloudflare account ID
- `R2_ACCESS_KEY_ID` - R2 API access key ID
- `R2_SECRET_ACCESS_KEY` - R2 API secret access key
- `R2_BUCKET_NAME` - R2 bucket name (e.g., `zitext-downloads`)

## Output Files

After successful build, files will be uploaded to R2 in this structure:

```
r2://your-bucket/v1.1.0/
├── ZITEXT-1.1.0-macOS-arm64.dmg
├── ZITEXT-1.1.0-macOS-arm64.dmg.sha256
├── ZITEXT-1.1.0-macOS-x64.dmg
├── ZITEXT-1.1.0-macOS-x64.dmg.sha256
├── ZITEXT-1.1.0-Windows-x64.msi
├── ZITEXT-1.1.0-Windows-x64.msi.sha256
├── ZITEXT-1.1.0-Windows-x64.exe
├── ZITEXT-1.1.0-Windows-x64.exe.sha256
├── ZITEXT-1.1.0-Linux-x64.AppImage
├── ZITEXT-1.1.0-Linux-x64.AppImage.sha256
├── ZITEXT-1.1.0-Linux-x64.AppImage.asc
├── ZITEXT-1.1.0-Linux-amd64.deb
├── ZITEXT-1.1.0-Linux-amd64.deb.sha256
└── ZITEXT-1.1.0-Linux-amd64.deb.asc
```

`latest.json` in the root of the bucket names the current version. The website
and the in-app update check read it. It is replaced last, after every installer
has been uploaded. From then on, the files of that version are not replaced.

## Build Time

Typical build times:
- macOS: ~10 minutes, plus signing and notarization
- Windows: ~10-15 minutes
- Linux: ~10-15 minutes

Total workflow time: ~25-30 minutes. Waiting for CI or for Apple can add to that.

## Troubleshooting

Signing, publishing, and building are separate jobs. After a temporary problem
(a notarization or timestamp server that doesn't answer, a failed upload), choose
**Re-run failed jobs**; the finished builds are used again. The unsigned builds
are kept for 7 days.

If a later job reports an incomplete set of files or a checksum that doesn't
match after a re-run, choose **Re-run all jobs**, as long as `latest.json` still
names the previous version.

Once `latest.json` names the version, publishing it again succeeds only with the
same files, and then uploads nothing. That is enough to finish a release that
stopped before the GitHub Release was created. Don't re-run a build or signing
job of a published version: it produces different files, and publishing refuses
them.

### macOS Notarization Fails
- Verify all Apple secrets are correct
- Check Apple Developer account is active and paid
- Review notarization logs in workflow output

### Windows Signing Fails
- Verify both certificate secrets and inspect the Authenticode verification output

### Linux Build Fails
- `Checksum mismatch` or a download from `127.0.0.1:9`: a tool is not pinned, or
  no longer the pinned one. See `scripts/linux-bundle-tools.sh`
- `Download of AppImage plugin failed. Using older built-in version instead.` is
  expected

### Build Provenance Fails
- Nothing has been published yet. Choose **Re-run failed jobs** when the
  [attestation service](https://www.githubstatus.com/) is available again

### R2 Upload Fails
- Verify R2 credentials are correct
- Check R2 bucket exists and is accessible
- Ensure R2 API token has "Object Read & Write" permissions

## Next Steps

After successful build:
1. Check R2 bucket to verify files are uploaded
2. Test download URLs: `https://pub-xxxxx.r2.dev/v1.1.0/ZITEXT-1.1.0-macOS-arm64.dmg`
3. Update website download links to point to new version
4. Test installation on each platform
