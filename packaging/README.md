# Packaging and releases

## Install

Follow the [installation instructions](../README.md#install). The installer requires `curl`, `jq`, `sha256sum` and `awk`. It selects the latest stable GitHub release and checks the exact asset against `SHA256SUMS.txt` before installation. The checksum detects corruption. It provides no independent signature.

| System | Installation |
|---|---|
| Debian or Ubuntu | Local `.deb` via `apt-get` |
| Fedora or RHEL with dnf | Local `.rpm` via `dnf` |
| Arch Linux | Tarball for a fresh install. Update pacman-owned binaries through their package manager. |
| Other supported Linux systems | Tarball |

Release builds target x86_64. Packages and tarballs use `/usr/bin/aoostar-lcd`. Configure `/etc/aoostar-lcd.toml` before enabling the service. DEB and RPM upgrades preserve local configuration changes.

## Cut a GitHub release

1. Update `crates/aoostar-lcd/Cargo.toml`, `Cargo.lock` and the [changelog](../CHANGELOG.md). Run the [development checks](../CONTRIBUTING.md#development-workflow).
2. Push the verified commit to the source repository. Check deployment, then inspect `publish/publish.sh --dry-run` in the private repository.
3. Run `publish/publish.sh "Release aoostar-lcd vX.Y.Z"`. Confirm `gh-main` matches the public `main` and wait for CI on that commit.
4. Run `git tag -a vX.Y.Z gh-main -m "aoostar-lcd vX.Y.Z"` and `git push github refs/tags/vX.Y.Z` with the actual version.
5. The [release workflow](../.github/workflows/release.yml) checks the tag and unit and reads highlights from the matching `## vX.Y.Z` section of the changelog. Download the tarball, DEB, RPM, `proxmox.sh` and `SHA256SUMS.txt`. Run `sha256sum --strict -c SHA256SUMS.txt`. Verify that the packages include the application license and the driver and font notices.

## Arch packages

`aur/PKGBUILD-git` builds public `main`. For the binary package, run `packaging/aur/publish.sh --dry-run` on Arch with `gh`, `jq`, `git` and `base-devel`. The helper checks the latest stable release against a successful tag workflow, verifies the tarball checksum, generates `PKGBUILD` and `.SRCINFO` from the local template, and builds the package. Run `packaging/aur/publish.sh --publish` with the maintainer's AUR SSH identity configured to push. Already published or older versions are skipped.
