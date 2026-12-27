#!/usr/bin/env bash
# Build the latest stable binary package from a verified GitHub release.
set -euo pipefail

case "${1:-}" in
  --dry-run|--publish) mode=$1 ;;
  *) echo 'usage: publish.sh --dry-run | --publish' >&2; exit 64 ;;
esac
readonly repo=nietonchique/aoostar-lcd
readonly aur='ssh://aur@aur.archlinux.org/aoostar-lcd-bin.git'
readonly name=aoostar-lcd-bin
script_dir=$(cd -- "$(dirname -- "$0")" && pwd)
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
cd "$work"

tag=$(gh api "repos/$repo/releases/latest" --jq 'select(.draft == false and .prerelease == false) | .tag_name')
[[ $tag =~ ^v[0-9]+\.[0-9]+\.[0-9]+$ ]] || { echo 'Expected a stable release tag' >&2; exit 1; }
version=${tag#v}
if [[ $mode == --publish ]]; then
  export GIT_TERMINAL_PROMPT=0
  git clone --quiet --single-branch --branch master "$aur" recipe
  current=$(awk '$1 == "pkgver" {print $3}' recipe/.SRCINFO)
  [[ $current =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || { echo 'Unexpected current AUR version' >&2; exit 1; }
  if (( $(vercmp "$version" "$current") <= 0 )); then
    echo "AUR $current already covers $tag"
    exit 0
  fi
else
  mkdir recipe
fi

# A release can be visible while the publishing job is still uploading files.
sha=$(gh api "repos/$repo/commits/$tag" --jq .sha)
[[ $sha =~ ^[0-9a-f]{40}$ ]]
gh api "repos/$repo/actions/workflows/release.yml/runs?branch=$tag&event=push&status=success&per_page=10" |
  jq -e --arg sha "$sha" --arg tag "$tag" 'any(.workflow_runs[]; .head_sha == $sha and .head_branch == $tag and .conclusion == "success")' >/dev/null || {
    echo "No completed successful release workflow for $tag at $sha" >&2
    exit 1
  }
asset="aoostar-lcd-$tag-x86_64-unknown-linux-gnu.tar.gz"
gh release download "$tag" --repo "$repo" --pattern "$asset" --pattern SHA256SUMS.txt
hash=$(awk -v file="$asset" '$2 == file { n++; digest=$1 } END { if (n != 1) exit 1; print digest }' SHA256SUMS.txt)
[[ $hash =~ ^[0-9a-f]{64}$ ]] || { echo 'Invalid archive checksum' >&2; exit 1; }
printf '%s  %s\n' "$hash" "$asset" | sha256sum --strict -c -

# Build only the local recipe. Never source the cloned PKGBUILD.
sed -e "s/@VERSION@/$version/g" -e "s/@SHA256@/$hash/g" "$script_dir/PKGBUILD.in" > PKGBUILD
makepkg --printsrcinfo > .SRCINFO
SRCDEST="$work" PKGDEST="$work" BUILDDIR="$work" makepkg --noconfirm --clean --nodeps
pkg=$(PKGDEST="$work" makepkg --packagelist)
[[ $(pacman -Qp "$pkg") == "$name $version-1" ]]
bsdtar -tf "$pkg" > files
for path in usr/bin/aoostar-lcd usr/lib/systemd/system/aoostar-lcd.service etc/aoostar-lcd.toml; do
  grep -Fxq "$path" files
done
printf 'Verified %s %s-1\n' "$name" "$version"
[[ $mode == --publish ]] || exit 0

install -m644 PKGBUILD .SRCINFO recipe/
cd recipe
parent=$(git rev-parse HEAD)
git update-index --add -- PKGBUILD .SRCINFO
maintainer=$(sed -n 's/^# Maintainer: //p' PKGBUILD)
revision=$(git -c user.name="${maintainer% <*}" -c user.email="$(sed -n 's/^# Maintainer: .*<\(.*\)>/\1/p' PKGBUILD)" \
  commit-tree "$(git write-tree)" -p "$parent" -m "$name $version-1")
git push origin "$revision:refs/heads/master"
[[ $(git ls-remote origin refs/heads/master | cut -f1) == "$revision" ]]
printf 'Published %s %s-1 at %s\n' "$name" "$version" "$revision"
