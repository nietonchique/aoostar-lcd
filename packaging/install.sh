#!/bin/sh
# One-command installer for aoostar-lcd: downloads the latest stable release
# package for this distro, verifies SHA256SUMS.txt over HTTPS, and installs it.
#
#   curl -fsSL https://raw.githubusercontent.com/nietonchique/aoostar-lcd/main/packaging/install.sh | sudo sh
#
# Override the GitHub repository via AOOSTAR_LCD_REPO="owner/repo".
# Never overwrites an existing /etc/aoostar-lcd.toml.
set -eu

REPO="${AOOSTAR_LCD_REPO:-nietonchique/aoostar-lcd}"

log() { printf 'install: %s\n' "$1"; }
die() { printf 'install: %s\n' "$1" >&2; exit 1; }

[ "$(id -u)" -eq 0 ] || die "run as root (sudo sh)"

case "$REPO" in
  */*)
    OWNER="${REPO%%/*}"
    NAME="${REPO#*/}"
    case "$NAME" in
      */*|'') die "invalid AOOSTAR_LCD_REPO format (expected owner/repo): $REPO" ;;
    esac
    case "$OWNER" in
      ''|*[!A-Za-z0-9._-]*) die "invalid repository owner: $OWNER" ;;
    esac
    case "$NAME" in
      ''|*[!A-Za-z0-9._-]*) die "invalid repository name: $NAME" ;;
    esac
    ;;
  *) die "invalid AOOSTAR_LCD_REPO format (expected owner/repo): $REPO" ;;
esac

for cmd in curl jq sha256sum awk; do
  command -v "$cmd" >/dev/null 2>&1 || die "missing required tool: $cmd"
done

UNAME_M="$(uname -m)"
case "$UNAME_M" in
  x86_64)
    TRIPLE="x86_64-unknown-linux-gnu"
    DEB_ARCH="amd64"
    RPM_ARCH="x86_64"
    ;;
  aarch64)
    TRIPLE="aarch64-unknown-linux-gnu"
    DEB_ARCH="arm64"
    RPM_ARCH="aarch64"
    ;;
  *)
    die "unsupported architecture: $UNAME_M"
    ;;
esac

fetch_https() {
  url="$1"
  out="$2"
  case "$url" in
    https://*) ;;
    *) die "refusing non-HTTPS URL: $url" ;;
  esac
  curl --proto '=https' --proto-redir '=https' \
    --connect-timeout 15 --max-time 120 \
    -fsSL -o "$out" "$url"
}

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

RELEASE_JSON="$TMP/release.json"
fetch_https "https://api.github.com/repos/$REPO/releases/latest" "$RELEASE_JSON"

if jq -e '.draft == true or .prerelease == true' "$RELEASE_JSON" >/dev/null 2>&1; then
  die "latest release is draft or prerelease"
fi

VERSION="$(jq -er '.tag_name // empty' "$RELEASE_JSON")" || die "cannot determine latest release version"
if ! printf '%s\n' "$VERSION" | grep -Eq '^v[0-9]+\.[0-9]+\.[0-9]+$'; then
  die "unexpected release version format (expected vMAJOR.MINOR.PATCH): $VERSION"
fi
log "selected release $VERSION ($UNAME_M)"

MODE="tar"
if command -v apt-get >/dev/null 2>&1; then
  MODE="deb"
elif command -v dnf >/dev/null 2>&1; then
  MODE="rpm"
elif command -v pacman >/dev/null 2>&1; then
  if pacman -Qo /usr/bin/aoostar-lcd >/dev/null 2>&1; then
    OWNER_PKG="$(pacman -Qoq /usr/bin/aoostar-lcd 2>/dev/null || echo "pacman package")"
    die "/usr/bin/aoostar-lcd is already owned by $OWNER_PKG; upgrade it via pacman/AUR instead"
  fi
  MODE="tar"
fi

select_single_asset() {
  jq_filter="$1"
  matches="$(jq -r "$jq_filter" "$RELEASE_JSON")"
  count="$(printf '%s\n' "$matches" | awk 'NF { c++ } END { print c + 0 }')"
  if [ "$count" -eq 0 ]; then
    die "no matching release asset found for mode=$MODE arch=$UNAME_M in $VERSION"
  fi
  if [ "$count" -gt 1 ]; then
    die "ambiguous release assets ($count matches) for mode=$MODE arch=$UNAME_M in $VERSION"
  fi
  printf '%s' "$matches" | awk 'NF { print; exit }'
}

case "$MODE" in
  deb)
    ASSET_LINE="$(select_single_asset ".assets[] | select(.name | test(\"^aoostar-lcd_.*_${DEB_ARCH}\\\\.deb$\")) | [.name, .browser_download_url] | @tsv")"
    ;;
  rpm)
    ASSET_LINE="$(select_single_asset ".assets[] | select(.name | test(\"^aoostar-lcd-.*\\\\.${RPM_ARCH}\\\\.rpm$\")) | [.name, .browser_download_url] | @tsv")"
    ;;
  tar)
    ASSET_LINE="$(select_single_asset ".assets[] | select(.name == \"aoostar-lcd-${VERSION}-${TRIPLE}.tar.gz\") | [.name, .browser_download_url] | @tsv")"
    ;;
esac

ASSET_NAME="$(printf '%s' "$ASSET_LINE" | cut -f1)"
ASSET_URL="$(printf '%s' "$ASSET_LINE" | cut -f2)"
case "$ASSET_NAME" in
  ''|*/*|*..*) die "invalid asset filename: $ASSET_NAME" ;;
esac

SUMS_LINE="$(select_single_asset '.assets[] | select(.name == "SHA256SUMS.txt") | [.name, .browser_download_url] | @tsv')"
SUMS_URL="$(printf '%s' "$SUMS_LINE" | cut -f2)"

SUMS_FILE="$TMP/SHA256SUMS.txt"
fetch_https "$SUMS_URL" "$SUMS_FILE"

EXPECTED_HASH="$(awk -v target="$ASSET_NAME" '
  {
    hash = $1
    file = $2
    sub(/^\*/, "", file)
    if (file == target) {
      if (length(hash) != 64 || hash !~ /^[0-9a-fA-F]+$/) { bad = 1 }
      count++
      found = hash
    }
  }
  END {
    if (bad || count != 1) { exit 1 }
    print found
  }
' "$SUMS_FILE")" || die "SHA256SUMS.txt does not contain exactly one valid SHA-256 entry for $ASSET_NAME"

ASSET_PATH="$TMP/$ASSET_NAME"
fetch_https "$ASSET_URL" "$ASSET_PATH"

printf '%s  %s\n' "$EXPECTED_HASH" "$ASSET_NAME" > "$TMP/verify.sha256"
(cd "$TMP" && sha256sum -c verify.sha256 >/dev/null) || die "SHA-256 verification failed for $ASSET_NAME"
log "verified $ASSET_NAME"

case "$MODE" in
  deb)
    apt-get install -y "$ASSET_PATH"
    ;;
  rpm)
    dnf install -y "$ASSET_PATH"
    ;;
  tar)
    PREFIX="aoostar-lcd-${VERSION}-${TRIPLE}"
    case "$VERSION" in
      v1.0.*|v1.1.*|v1.2.0)
        set -- "$PREFIX/LICENSE-MIT" "$PREFIX/LICENSE-APACHE" ;;
      *)
        set -- "$PREFIX/LICENSE" "$PREFIX/asterctl-lcd/LICENSE-MIT" \
          "$PREFIX/asterctl-lcd/LICENSE-APACHE" "$PREFIX/fonts/OFL.txt" "$PREFIX/fonts/OFL-Noto.txt" ;;
    esac
    tar -C "$TMP" -xzf "$ASSET_PATH" \
      "$PREFIX/aoostar-lcd" "$PREFIX/aoostar-lcd.service" "$PREFIX/config.example.toml" "$@"
    for notice do
      install -Dm644 "$TMP/$notice" "/usr/share/licenses/aoostar-lcd/${notice#*/}"
    done
    install -Dm755 "$TMP/${PREFIX}/aoostar-lcd" /usr/bin/aoostar-lcd
    if [ ! -f /etc/aoostar-lcd.toml ]; then
      install -Dm644 "$TMP/${PREFIX}/config.example.toml" /etc/aoostar-lcd.toml
    fi
    install -Dm644 "$TMP/${PREFIX}/aoostar-lcd.service" /usr/lib/systemd/system/aoostar-lcd.service
    systemctl daemon-reload
    ;;
esac

log "installed $VERSION; edit /etc/aoostar-lcd.toml, then:"
log "  systemctl enable --now aoostar-lcd"
