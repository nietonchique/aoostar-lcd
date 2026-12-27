#!/usr/bin/env bash
# Proxmox VE / Proxmox Backup Server host installer for a local Debian package.
set -euo pipefail

ROOT="${PROXMOX_LCD_ROOT:-}"
BIN="${PROXMOX_LCD_BIN:-/usr/bin/aoostar-lcd}"

CONFIG="/etc/aoostar-lcd.toml"
TOKEN_FILE="/etc/aoostar-lcd/proxmox.token"
SERVICE="aoostar-lcd.service"
PVE_USER="aoostar-lcd@pve"
PVE_TOKEN="lcd"
PVE_ROLE="PVEAuditor"
DEFAULT_SERIAL="/dev/serial/by-id/usb-Synwit_USB_Virtual_COM-if00"

CMD="" DEB="" KIND="" KIND_SET=0 URL="" URL_SET=0 CA_FILE="" CA_SET=0
DEVICE="" DEVICE_SET=0 TOK_SET=0 PROVISION_PVE=0
FIXTURE="" OUT_DIR="" DRY_RUN=0 NODE="" TMP=""
DISKS=() ZFS_POOLS=()

trap '[[ -n "$TMP" ]] && rm -rf "$TMP"' EXIT
mk_tmp() { [[ -n "$TMP" ]] || TMP="$(mktemp -d)"; }
log() { printf 'proxmox-lcd: %s\n' "$1"; }
warn() { printf 'proxmox-lcd: warning: %s\n' "$1" >&2; }
die() { printf 'proxmox-lcd: error: %s\n' "$1" >&2; exit 1; }
rpath() { printf '%s%s' "${ROOT%/}" "$1"; }
unroot() { local p="${ROOT%/}"; if [[ -n "$p" && "$1" == "$p"/* ]]; then printf '%s' "${1#"$p"}"; else printf '%s' "$1"; fi; }
tquote() { jq -Rn --arg v "$1" '$v'; }
require_root() { [[ "$DRY_RUN" -eq 1 || -n "$ROOT" || "$(id -u)" -eq 0 ]] || die "run as root"; }

usage() {
  cat <<'EOF'
Usage: proxmox.sh <command> [options]

Commands:
  install    Install matching --deb, verify [proxmox] support, write/merge
             config preserving existing settings, check, and enable service
  configure  Detect host/hardware, safely update config, and run check
  diagnose   Inspect PVE/PBS, binary support, serial device, config, token,
             CA cert, live check, and systemd service status
  preview    Render all pages via aoostar-lcd snapshot + preview into --out-dir
  update     Upgrade via matching --deb, verify support, preserve config, and
             restart service if previously active
  remove     Disable/stop service and remove package (always preserves config)

Options:
  --deb PATH             Local matching .deb (required for install/update)
  --kind pve|pbs         Override auto-detected Proxmox product
  --url HTTPS_ORIGIN     Override API URL (https://host:port, no path)
  --device PATH          Override LCD serial device path
  --token-file PATH      Root-only token file (default: /etc/aoostar-lcd/proxmox.token)
  --ca-file PATH         PEM CA/self-signed cert path ("" for WebPKI roots)
  --provision-pve-token  Opt-in: create aoostar-lcd@pve!lcd (PVEAuditor, privsep=1)
                         if neither user, ACL, nor token file exists (PBS: manual)
  --config PATH          Config path (default: /etc/aoostar-lcd.toml)
  --fixture PATH         Snapshot JSON for preview instead of live snapshot
  --out-dir PATH         Output directory for preview PNGs
  --dry-run              Show planned changes without modifying the host
EOF
}

# --- Host & hardware detection ------------------------------------------------

is_self_signed() {
  local c="$1" s i
  [[ -r "$c" ]] || return 1
  command -v openssl >/dev/null 2>&1 || return 0
  s="$(openssl x509 -in "$c" -noout -subject 2>/dev/null | sed 's/^subject=[[:space:]]*//' || true)"
  i="$(openssl x509 -in "$c" -noout -issuer 2>/dev/null | sed 's/^issuer=[[:space:]]*//' || true)"
  [[ -n "$s" && "$s" == "$i" ]]
}

pick_san() {
  local c="$1"; shift
  command -v openssl >/dev/null 2>&1 || return 1
  local raw tok dns=() ips=() cand x
  raw="$(openssl x509 -in "$c" -noout -ext subjectAltName 2>/dev/null || true)"
  [[ -n "$raw" ]] || return 1
  while IFS= read -r tok; do
    tok="${tok#"${tok%%[![:space:]]*}"}"; tok="${tok%"${tok##*[![:space:]]}"}"
    case "$tok" in
      DNS:*) [[ "${tok#DNS:}" != *"*"* ]] && dns+=("${tok#DNS:}") ;;
      "IP Address:"*) ips+=("${tok#IP Address:}") ;;
    esac
  done < <(printf '%s\n' "$raw" | tr ',' '\n')
  for cand in "$@"; do
    for x in "${dns[@]}"; do [[ "${x,,}" == "${cand,,}" ]] && { printf '%s' "$x"; return 0; }; done
    for x in "${ips[@]}"; do [[ "$x" == "$cand" ]] && { printf '%s' "$x"; return 0; }; done
  done
  [[ "${#dns[@]}" -gt 0 ]] && { printf '%s' "${dns[0]}"; return 0; }
  [[ "${#ips[@]}" -gt 0 ]] && { printf '%s' "${ips[0]}"; return 0; }
  return 1
}

detect_host() {
  local has_pve=0 has_pbs=0
  { command -v pveversion >/dev/null 2>&1 || [[ -d "$(rpath /etc/pve)" ]]; } && has_pve=1
  { command -v proxmox-backup-manager >/dev/null 2>&1 || [[ -d "$(rpath /etc/proxmox-backup)" ]]; } && has_pbs=1

  if [[ -z "$KIND" ]]; then
    if [[ "$has_pve" -eq 1 && "$has_pbs" -eq 1 ]]; then die "both PVE and PBS detected; pass --kind pve|pbs"
    elif [[ "$has_pve" -eq 1 ]]; then KIND="pve"
    elif [[ "$has_pbs" -eq 1 ]]; then KIND="pbs"
    else die "neither PVE nor PBS detected; pass --kind pve|pbs"
    fi
  fi
  [[ "$KIND" == "pve" || "$KIND" == "pbs" ]] || die "invalid --kind: $KIND"

  local short fqdn host="" port=8006 cert="" local_link
  short="$(hostname -s 2>/dev/null || hostname 2>/dev/null || printf 'localhost')"
  fqdn="$(hostname -f 2>/dev/null || printf '%s' "$short")"

  if [[ "$KIND" == "pve" ]]; then
    local_link="$(rpath /etc/pve/local)"
    if [[ -L "$local_link" ]]; then NODE="$(basename "$(readlink "$local_link")")"; else NODE="$short"; fi
    if [[ "$CA_SET" -eq 0 ]]; then
      if [[ -f "$(rpath /etc/pve/local/pveproxy-ssl.pem)" ]]; then
        cert="$(rpath /etc/pve/local/pveproxy-ssl.pem)"
        if is_self_signed "$cert"; then CA_FILE="/etc/pve/local/pveproxy-ssl.pem"; else CA_FILE=""; fi
      elif [[ -f "$(rpath /etc/pve/pve-root-ca.pem)" ]]; then
        cert="$(rpath /etc/pve/local/pve-ssl.pem)"
        CA_FILE="/etc/pve/pve-root-ca.pem"
      fi
    fi
  else
    port=8007; NODE="localhost"
    cert="$(rpath /etc/proxmox-backup/proxy.pem)"
    if [[ "$CA_SET" -eq 0 && -f "$cert" ]] && is_self_signed "$cert"; then
      CA_FILE="/etc/proxmox-backup/proxy.pem"
    fi
  fi

  if [[ -z "$URL" ]]; then
    [[ -r "$cert" ]] && host="$(pick_san "$cert" "$fqdn" "$short" "$NODE" localhost 127.0.0.1 || true)"
    host="${host:-${fqdn:-$short}}"
    [[ "$host" == *:* && "$host" != \[*\] ]] && host="[$host]"
    URL="https://${host}:${port}"
  fi
  [[ "$URL" == https://* ]] || die "URL must use https:// (insecure HTTP forbidden): $URL"

  # Synwit serial device
  if [[ "$DEVICE_SET" -eq 0 ]]; then
    local sdir matches=()
    sdir="$(rpath /dev/serial/by-id)"
    DEVICE="$DEFAULT_SERIAL"
    if [[ ! -e "${sdir}/usb-Synwit_USB_Virtual_COM-if00" && ! -L "${sdir}/usb-Synwit_USB_Virtual_COM-if00" && -d "$sdir" ]]; then
      shopt -s nullglob; matches=("$sdir"/usb-Synwit*); shopt -u nullglob
      if [[ "${#matches[@]}" -gt 0 ]]; then DEVICE="$(unroot "${matches[0]}")"; fi
    fi
  fi

  # Physical disks (/dev/disk/by-id)
  DISKS=()
  local ddir entry base tgt prio nv=0 hdd=0 name dtype tran link
  ddir="$(rpath /dev/disk/by-id)"
  if [[ -d "$ddir" ]] && command -v lsblk >/dev/null 2>&1; then
    declare -A bprio=() blink=()
    shopt -s nullglob
    for entry in "$ddir"/*; do
      base="$(basename "$entry")"
      case "$base" in *-part[0-9]*|usb-*|dm-*|lvm-*|md-*) continue ;; esac
      tgt="$(readlink -f "$entry" 2>/dev/null || true)"; [[ -n "$tgt" ]] || continue
      tgt="$(unroot "$tgt")"
      case "$base" in
        nvme-eui.*) prio=30 ;; nvme-*) prio=10 ;; ata-*) prio=15 ;; scsi-*) prio=20 ;; wwn-*) prio=40 ;; *) prio=50 ;;
      esac
      if [[ -z "${bprio[$tgt]:-}" ]] || (( prio < bprio[$tgt] )); then
        bprio[$tgt]="$prio"; blink[$tgt]="$(unroot "$entry")"
      fi
    done
    shopt -u nullglob
    while IFS=$'\t' read -r name dtype tran; do
      [[ "$dtype" == "disk" ]] || continue
      case "${tran,,}" in usb|iscsi|fc|nbd) continue ;; esac
      case "$name" in /dev/loop*|/dev/ram*|/dev/zram*|/dev/sr*|/dev/zd*|/dev/dm-*) continue ;; esac
      link="${blink[$name]:-}"; [[ -n "$link" ]] || continue
      if [[ "${tran,,}" == "nvme" || "$name" == /dev/nvme* ]]; then
        nv=$((nv + 1)); (( nv <= 99 )) && DISKS+=("NV${nv}|nvme|${link}")
      else
        hdd=$((hdd + 1)); (( hdd <= 999 )) && DISKS+=("H${hdd}|hdd|${link}")
      fi
    done < <(lsblk -dnpo NAME,TYPE,TRAN 2>/dev/null | awk '{printf "%s\t%s\t%s\n",$1,$2,$3}' || true)
  fi

  # ZFS pools
  ZFS_POOLS=()
  if command -v zpool >/dev/null 2>&1; then
    local p
    while IFS= read -r p; do [[ -n "$p" ]] && ZFS_POOLS+=("$p"); done < <(zpool list -H -o name 2>/dev/null || true)
  fi
}

# --- Package install & [proxmox] support gate ---------------------------------

install_local_deb() {
  [[ -n "$DEB" ]] || die "local --deb /path/to/aoostar-lcd_<ver>_<arch>.deb is required while published releases lack [proxmox] support"
  [[ -f "$DEB" ]] || die "local .deb not found: $DEB"
  local pkg arch host_arch abs
  pkg="$(dpkg-deb -f "$DEB" Package 2>/dev/null || true)"
  arch="$(dpkg-deb -f "$DEB" Architecture 2>/dev/null || true)"
  host_arch="$(dpkg --print-architecture 2>/dev/null || true)"
  [[ "$pkg" == "aoostar-lcd" ]] || die "expected package 'aoostar-lcd', got '${pkg:-unknown}'"
  [[ -n "$arch" && ( -z "$host_arch" || "$arch" == "$host_arch" || "$arch" == "all" ) ]] \
    || die ".deb arch '${arch:-unknown}' does not match host '${host_arch}'"
  abs="$(readlink -f "$DEB")"
  if [[ "$DRY_RUN" -eq 1 ]]; then
    log "[dry-run] apt-get install --reinstall -y -o Dpkg::Options::=--force-confold $abs"
    return 0
  fi
  DEBIAN_FRONTEND=noninteractive apt-get install --reinstall -y -o Dpkg::Options::=--force-confold "$abs"
}

supports_proxmox() {
  [[ -x "$BIN" ]] || return 1
  mk_tmp
  local probe="${TMP}/probe-${1}.toml" port=8006 s
  [[ "$1" == "pbs" ]] && port=8007
  {
    printf '[display]\ndevice = "/dev/null"\nlanguage = "en"\n'
    for s in docker gpu systemd hwmon volumes cgroups pools datasets smart alerts queue proxmox; do
      printf '[sources.%s]\nenabled = false\n' "$s"
    done
    printf '[proxmox]\nkind = "%s"\nnode = "probe"\nurl = "https://127.0.0.1:%d"\ntoken_file = "/etc/aoostar-lcd/proxmox.token"\n' "$1" "$port"
  } > "$probe"
  "$BIN" check --config "$probe" >/dev/null 2>&1
}

require_proxmox_support() {
  if [[ "$DRY_RUN" -eq 1 && ! -x "$BIN" ]]; then
    warn "[dry-run] $BIN not installed yet; [proxmox] support probe runs after install"
    return 0
  fi
  supports_proxmox "$1" || die "installed $BIN lacks [proxmox] support; refusing to configure or enable ${SERVICE}"
}

# --- Root-only token file check & explicit opt-in PVE provisioning ------------

check_token() {
  local p="$1" k="$2" meta owner mode val
  [[ ! -L "$p" ]] || { warn "token_file must not be a symlink: $p"; return 1; }
  [[ -f "$p" ]] || return 2
  meta="$(stat -c '%u:%a' "$p" 2>/dev/null || true)"
  owner="${meta%%:*}"; mode="${meta#*:}"
  [[ -n "$ROOT" || "$owner" == "0" ]] || { warn "token_file must be root-owned (uid 0): $p"; return 1; }
  [[ "$mode" == "600" || "$mode" == "400" ]] || { warn "token_file mode must be 0600 or 0400 (got 0${mode}): $p"; return 1; }
  [[ -r "$p" ]] || { warn "token_file unreadable: $p"; return 1; }
  val="$(tr -d '\r\n' < "$p")"
  [[ -n "$val" ]] || { warn "token_file is empty: $p"; return 1; }
  case "$val" in
    PVEAPIToken=*|PBSAPIToken=*) warn "omit PVEAPIToken=/PBSAPIToken= prefix in $p"; return 1 ;;
  esac
  if [[ "$k" == "pve" && "$val" != *"!"*"="* ]]; then warn "PVE token expected 'user@realm!id=secret': $p"; return 1; fi
  if [[ "$k" == "pbs" && "$val" != *"!"*":"* ]]; then warn "PBS token expected 'user@realm!id:secret': $p"; return 1; fi
  return 0
}

print_token_help() {
  local kind="${1:-$KIND}" tok="${2:-$TOKEN_FILE}" d
  d="$(dirname "$tok")"
  if [[ "$kind" == "pve" ]]; then
    cat <<EOF
Manual PVE token setup (or re-run with --provision-pve-token):
  pveum user add ${PVE_USER} --comment "aoostar-lcd read-only"
  pveum user token add ${PVE_USER} ${PVE_TOKEN} --privsep 1 --comment "aoostar-lcd"
  pveum acl modify / --users ${PVE_USER} --roles ${PVE_ROLE}
  pveum acl modify / --tokens '${PVE_USER}!${PVE_TOKEN}' --roles ${PVE_ROLE}
  [ -d '${d}' ] || install -d -m 0700 -o root -g root '${d}'
  (umask 077 && printf '%s\n' '${PVE_USER}!${PVE_TOKEN}=<SECRET>' > '${tok}')
EOF
  else
    cat <<EOF
Manual PBS token setup:
  proxmox-backup-manager user create aoostar-lcd@pbs --comment "aoostar-lcd read-only"
  proxmox-backup-manager user generate-token aoostar-lcd@pbs lcd --comment "aoostar-lcd"
  proxmox-backup-manager acl update / Audit --auth-id 'aoostar-lcd@pbs'
  proxmox-backup-manager acl update / Audit --auth-id 'aoostar-lcd@pbs!lcd'
  [ -d '${d}' ] || install -d -m 0700 -o root -g root '${d}'
  (umask 077 && printf '%s\n' 'aoostar-lcd@pbs!lcd:<SECRET>' > '${tok}')
EOF
  fi
}

provision_pve_token() {
  if [[ "$KIND" != "pve" ]]; then log "PBS token setup is manual:"; print_token_help pbs "$TOKEN_FILE"; return 0; fi
  [[ ! -e "$TOKEN_FILE" && ! -L "$TOKEN_FILE" ]] || die "refusing to overwrite existing token file: $TOKEN_FILE"
  local full="${PVE_USER}!${PVE_TOKEN}" users acls
  users="$(pveum user list --output-format json)" || die "pveum user list failed"
  jq -e 'type == "array"' <<<"$users" >/dev/null || die "unexpected pveum user list JSON"
  jq -e --arg u "$PVE_USER" 'any(.[]; .userid == $u)' <<<"$users" >/dev/null && die "refusing to modify existing PVE user ${PVE_USER}"

  acls="$(pveum acl list --output-format json)" || die "pveum acl list failed"
  jq -e 'type == "array"' <<<"$acls" >/dev/null || die "unexpected pveum acl list JSON"
  jq -e --arg u "$PVE_USER" --arg t "$full" 'any(.[]; .ugid == $u or .ugid == $t)' <<<"$acls" >/dev/null \
    && die "refusing to modify existing PVE ACLs for ${PVE_USER}/${full}"

  if [[ "$DRY_RUN" -eq 1 ]]; then
    log "[dry-run] create ${full} (${PVE_ROLE}, privsep=1) -> 0600 ${TOKEN_FILE}"
    return 0
  fi

  pveum user add "$PVE_USER" --comment "aoostar-lcd read-only"
  local tj id sec dir tmpf
  tj="$(pveum user token add "$PVE_USER" "$PVE_TOKEN" --privsep 1 --comment "aoostar-lcd" --output-format json)"
  id="$(jq -er '."full-tokenid" // empty' <<<"$tj" 2>/dev/null || printf '%s' "$full")"
  sec="$(jq -er '.value // empty' <<<"$tj")" || die "pveum returned no token secret"
  pveum acl modify / --users "$PVE_USER" --roles "$PVE_ROLE"
  pveum acl modify / --tokens "$id" --roles "$PVE_ROLE"

  dir="$(dirname "$TOKEN_FILE")"
  if [[ ! -d "$dir" ]]; then
    if [[ -n "$ROOT" ]]; then install -d -m 0700 "$dir"; else install -d -m 0700 -o root -g root "$dir"; fi
  fi
  tmpf="$(mktemp "${dir}/.token.XXXXXX")"
  chmod 0600 "$tmpf"
  [[ -z "$ROOT" ]] && chown root:root "$tmpf"
  printf '%s=%s\n' "$id" "$sec" > "$tmpf"
  if ! ln "$tmpf" "$TOKEN_FILE" 2>/dev/null; then
    rm -f "$tmpf"
    die "refusing to overwrite existing token file: $TOKEN_FILE"
  fi
  rm -f "$tmpf"
  log "provisioned ${id} (${PVE_ROLE}, privsep=1) -> ${TOKEN_FILE}"
}

# --- Safe config writing (preserves existing user settings) -------------------

backup_config() {
  [[ -f "$CONFIG" ]] || return 0
  local tag base dst n=1
  tag="$(date +%Y-%m-%d)"
  base="${CONFIG}.bak-${tag}"
  dst="$base"
  [[ -e "$dst" ]] && dst="${base}-$(date +%H%M%S)"
  while [[ -e "$dst" ]]; do dst="${base}-$(date +%H%M%S)-${n}"; n=$((n + 1)); done
  cp -p "$CONFIG" "$dst"
  log "backed up existing config to $dst"
}

is_stock_config() {
  [[ -s "$CONFIG" ]] || return 0
  if [[ "$CONFIG" == "/etc/aoostar-lcd.toml" ]] && command -v dpkg-query >/dev/null 2>&1; then
    local pkg_m cur_m
    pkg_m="$(dpkg-query -W -f='${Conffiles}\n' aoostar-lcd 2>/dev/null | awk '$1=="/etc/aoostar-lcd.toml"{print $2;exit}' || true)"
    cur_m="$(md5sum "$CONFIG" 2>/dev/null | awk '{print $1}' || true)"
    [[ -n "$pkg_m" && "$pkg_m" == "$cur_m" ]] && return 0
  fi
  local ex
  ex="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/../config.example.toml"
  [[ -f "$ex" ]] && cmp -s "$CONFIG" "$ex"
}

emit_disks() {
  local item l k b
  for item in "${DISKS[@]}"; do
    IFS='|' read -r l k b <<<"$item"
    printf '\n[[disk]]\nlabel = %s\nkind = %s\nby_id = %s\n' "$(tquote "$l")" "$(tquote "$k")" "$(tquote "$b")"
  done
}

emit_zfs() {
  [[ "${#ZFS_POOLS[@]}" -gt 0 ]] || return 0
  local arr
  arr="$(printf '%s\n' "${ZFS_POOLS[@]}" | jq -Rsc 'split("\n")[:-1]')"
  printf '\n[zfs]\npools = %s\n' "$arr"
}

emit_proxmox() {
  printf '\n[proxmox]\nkind = %s\nnode = %s\nurl = %s\ntoken_file = %s\n' \
    "$(tquote "$KIND")" "$(tquote "$NODE")" "$(tquote "$URL")" "$(tquote "$TOKEN_FILE")"
  [[ -n "$CA_FILE" ]] && printf 'ca_file = %s\n' "$(tquote "$CA_FILE")"
  return 0
}

write_config() {
  mk_tmp
  local staged="${TMP}/aoostar-lcd.toml"

  if is_stock_config; then
    {
      printf '# AOOSTAR front-panel status display — Proxmox (%s) configuration.\n' "${KIND^^}"
      printf '[display]\ndevice = %s\nlanguage = "auto"\n\n[sources.docker]\nenabled = false\n' "$(tquote "$DEVICE")"
      if ! { command -v nvidia-smi >/dev/null 2>&1 && nvidia-smi -L >/dev/null 2>&1; }; then
        printf '\n[sources.gpu]\nenabled = false\n'
      fi
      emit_disks
      printf '\n[[volume]]\nlabel = "ROOT"\npath = "/"\n'
      emit_zfs
      emit_proxmox
    } > "$staged"
  else
    local qd="" qk qn qu qt qc=""
    [[ "$DEVICE_SET" -eq 1 ]] && qd="$(tquote "$DEVICE")"
    qk="$(tquote "$KIND")"; qn="$(tquote "$NODE")"; qu="$(tquote "$URL")"; qt="$(tquote "$TOKEN_FILE")"
    [[ -n "$CA_FILE" ]] && qc="$(tquote "$CA_FILE")"
    awk -v qd="$qd" -v qk="$qk" -v qn="$qn" -v qu="$qu" -v qt="$qt" -v qc="$qc" \
        -v ca_set="$CA_SET" -v url_set="$URL_SET" -v kind_set="$KIND_SET" -v tok_set="$TOK_SET" '
      function flush_p() {
        if (!sk) print "kind = " qk
        if (!sn) print "node = " qn
        if (!su) print "url = " qu
        if (!st) print "token_file = " qt
        if (!sc && ca_set && qc != "") print "ca_file = " qc
      }
      /^[[:space:]]*\[/ {
        if (sec == "display" && qd != "" && !sd) print "device = " qd
        if (sec == "proxmox") flush_p()
        if ($0 ~ /^[[:space:]]*\[display\][[:space:]]*(#.*)?$/) sec = "display"
        else if ($0 ~ /^[[:space:]]*\[proxmox\][[:space:]]*(#.*)?$/) sec = "proxmox"
        else sec = "other"
        print; next
      }
      sec == "display" && qd != "" && /^[[:space:]]*device[[:space:]]*=/ { sd=1; print "device = " qd; next }
      sec == "proxmox" {
        if (/^[[:space:]]*kind[[:space:]]*=/)       { sk=1; if (kind_set) { print "kind = " qk; next } }
        if (/^[[:space:]]*node[[:space:]]*=/)       { sn=1 }
        if (/^[[:space:]]*url[[:space:]]*=/)        { su=1; if (url_set)  { print "url = " qu; next } }
        if (/^[[:space:]]*token_file[[:space:]]*=/) { st=1; if (tok_set)  { print "token_file = " qt; next } }
        if (/^[[:space:]]*ca_file[[:space:]]*=/)    { sc=1; if (ca_set)   { if (qc != "") print "ca_file = " qc; next } }
      }
      { print }
      END {
        if (sec == "display" && qd != "" && !sd) print "device = " qd
        if (sec == "proxmox") flush_p()
      }
    ' "$CONFIG" > "$staged"
    {
      grep -Eq '^[[:space:]]*\[\[disk\]\]' "$CONFIG" || emit_disks
      grep -Eq '^[[:space:]]*\[zfs\][[:space:]]*(#.*)?$' "$CONFIG" || emit_zfs
      grep -Eq '^[[:space:]]*\[proxmox\][[:space:]]*(#.*)?$' "$CONFIG" || emit_proxmox
    } >> "$staged"
  fi

  if [[ "$DRY_RUN" -eq 1 ]]; then
    log "[dry-run] proposed ${CONFIG}:"
    cat "$staged"
    return 0
  fi

  # Validate merged effective token_file and staged config BEFORE overwriting live config.
  local eff_kind eff_tok rc=0
  eff_kind="$(read_cfg_key_from "$staged" proxmox kind)"
  eff_tok="$(read_cfg_key_from "$staged" proxmox token_file)"
  eff_kind="${eff_kind:-$KIND}"
  eff_tok="${eff_tok:-$TOKEN_FILE}"

  check_token "$eff_tok" "$eff_kind" || rc=$?
  if [[ "$rc" -eq 2 ]]; then
    warn "token file missing (${eff_tok}); live config (${CONFIG}) and ${SERVICE} left untouched"
    print_token_help "$eff_kind" "$eff_tok"
    return 1
  elif [[ "$rc" -ne 0 ]]; then
    die "invalid token file (${eff_tok}); live config (${CONFIG}) left untouched"
  fi

  "$BIN" check --config "$staged" \
    || die "staged config failed '$BIN check'; live config (${CONFIG}) left untouched"

  local dir tmpc
  dir="$(dirname "$CONFIG")"; mkdir -p "$dir"
  backup_config
  tmpc="$(mktemp "${dir}/.aoostar-lcd.toml.XXXXXX")"
  cp "$staged" "$tmpc"
  if [[ -f "$CONFIG" ]]; then
    chmod --reference="$CONFIG" "$tmpc"
    chown --reference="$CONFIG" "$tmpc"
  else
    chmod 0644 "$tmpc"
  fi
  mv "$tmpc" "$CONFIG"
  log "validated and wrote $CONFIG"
}

read_cfg_key_from() {
  local file="$1" s="$2" k="$3"
  [[ -f "$file" ]] || return 0
  awk -v s="$s" -v k="$k" '
    /^[[:space:]]*\[/ { cur=$0; gsub(/^[[:space:]]*\[+|\][[:space:]]*(#.*)?$/,"",cur); next }
    cur==s && $0 ~ "^[[:space:]]*" k "[[:space:]]*=" {
      v=$0; sub("^[[:space:]]*" k "[[:space:]]*=[[:space:]]*","",v)
      sub(/[[:space:]]*#.*$/,"",v); sub(/[[:space:]]*$/,"",v)
      if (v ~ /^".*"$/ || v ~ /^\047.*\047$/) v=substr(v,2,length(v)-2)
      print v; exit
    }
  ' "$file"
}

read_cfg_key() { read_cfg_key_from "$CONFIG" "$1" "$2"; }

device_exists() {
  local d="$1"
  [[ -n "$d" ]] && { [[ -e "$d" || -L "$d" || -e "$(rpath "$d")" || -L "$(rpath "$d")" ]]; }
}

resolve_heartbeat_path() {
  local hb
  hb="$(read_cfg_key display heartbeat)"
  hb="${hb:-/run/aoostar-lcd/heartbeat}"
  if [[ -n "$ROOT" && "$hb" != "${ROOT%/}"/* ]]; then
    rpath "$hb"
  else
    printf '%s' "$hb"
  fi
}

service_start_and_verify_heartbeat() {
  local action="$1"
  command -v systemctl >/dev/null 2>&1 || return 0
  mk_tmp
  local marker="${TMP}/hb.marker" hb_cfg hb_path eff_dev timeout steps i
  hb_cfg="$(read_cfg_key display heartbeat)"; hb_cfg="${hb_cfg:-/run/aoostar-lcd/heartbeat}"
  hb_path="$(resolve_heartbeat_path)"
  eff_dev="$(read_cfg_key display device)"; eff_dev="${eff_dev:-$DEVICE}"
  timeout="${PROXMOX_LCD_HEARTBEAT_TIMEOUT:-15}"

  touch "$marker"
  if [[ "$action" == "enable" ]]; then
    systemctl enable "$SERVICE"
    systemctl restart "$SERVICE"
  else
    systemctl restart "$SERVICE"
  fi

  steps=$(( timeout * 5 ))
  for ((i = 0; i <= steps; i++)); do
    if [[ -f "$hb_path" && "$hb_path" -nt "$marker" ]]; then
      log "service heartbeat confirmed (${hb_cfg})"
      return 0
    fi
    (( i < steps )) && sleep 0.2
  done

  if ! device_exists "$eff_dev"; then
    die "heartbeat (${hb_cfg}) did not update within ${timeout}s; LCD serial device missing: ${eff_dev}. Connect the Synwit USB cable or re-run with --device /dev/serial/by-id/<device>, then check 'proxmox.sh diagnose'."
  fi
  die "heartbeat (${hb_cfg}) did not update within ${timeout}s after ${action} of ${SERVICE}; inspect 'journalctl -u ${SERVICE} -n 50' and 'proxmox.sh diagnose'."
}

# --- Commands -----------------------------------------------------------------

cmd_install() {
  require_root; detect_host; install_local_deb; require_proxmox_support "$KIND"
  [[ "$PROVISION_PVE" -eq 1 ]] && provision_pve_token
  write_config
  [[ "$DRY_RUN" -eq 1 ]] && return 0
  service_start_and_verify_heartbeat enable
}

cmd_configure() {
  require_root; detect_host; require_proxmox_support "$KIND"
  [[ "$PROVISION_PVE" -eq 1 ]] && provision_pve_token
  write_config
  [[ "$DRY_RUN" -eq 1 ]] && return 0
  if command -v systemctl >/dev/null 2>&1 && systemctl is-active --quiet "$SERVICE" 2>/dev/null; then
    service_start_and_verify_heartbeat restart
  fi
}

cmd_diagnose() {
  local issues=0 ck cu ct ca rc=0 hca eff_dev hb_cfg hb_path
  [[ -z "$KIND" && -f "$CONFIG" ]] && KIND="$(read_cfg_key proxmox kind)"
  if [[ -n "$KIND" || -d "$(rpath /etc/pve)" || -d "$(rpath /etc/proxmox-backup)" ]] \
    || command -v pveversion >/dev/null 2>&1 || command -v proxmox-backup-manager >/dev/null 2>&1; then
    detect_host
  else
    [[ "$DEVICE_SET" -eq 0 ]] && DEVICE="$DEFAULT_SERIAL"
  fi

  if [[ "$DEVICE_SET" -eq 1 ]]; then
    eff_dev="$DEVICE"
  else
    eff_dev="$(read_cfg_key display device)"
    eff_dev="${eff_dev:-$DEVICE}"
  fi

  printf 'Kind    : %s (node=%s)\n' "${KIND:-unknown}" "${NODE:-unknown}"
  if device_exists "$eff_dev"; then
    printf 'Serial  : %s (present)\n' "$eff_dev"
  else
    printf 'Serial  : %s (missing — connect Synwit USB cable or set --device /dev/serial/by-id/<device>)\n' "$eff_dev"
    issues=$((issues + 1))
  fi

  if [[ -x "$BIN" ]] && supports_proxmox "${KIND:-pve}"; then
    printf 'Binary  : OK (%s)\n' "$("$BIN" --version 2>/dev/null || printf unknown)"
  else
    printf 'Binary  : UNSUPPORTED or missing (%s)\n' "$BIN"; issues=$((issues + 1))
  fi

  if [[ -f "$CONFIG" ]]; then
    ck="$(read_cfg_key proxmox kind)"; cu="$(read_cfg_key proxmox url)"
    ct="$(read_cfg_key proxmox token_file)"; ca="$(read_cfg_key proxmox ca_file)"
    printf 'Config  : %s (kind=%s url=%s ca=%s)\n' "$CONFIG" "${ck:-?}" "${cu:-?}" "${ca:-WebPKI}"
    if [[ -n "$ct" && -n "$ck" ]]; then
      check_token "$ct" "$ck" || rc=$?
      if [[ "$rc" -eq 0 ]]; then printf 'Token   : OK (%s)\n' "$ct"
      else printf 'Token   : INVALID/MISSING (%s)\n' "$ct"; issues=$((issues + 1)); fi
    else
      printf 'Token   : UNCONFIGURED\n'; issues=$((issues + 1))
    fi
    if [[ -n "$ca" ]]; then
      if [[ -r "$ca" ]]; then hca="$ca"; else hca="$(rpath "$ca")"; fi
      if grep -q "BEGIN CERTIFICATE" "$hca" 2>/dev/null; then printf 'CA cert : OK (%s)\n' "$ca"
      else printf 'CA cert : INVALID (%s)\n' "$ca"; issues=$((issues + 1)); fi
    fi
    if [[ -x "$BIN" ]] && "$BIN" check --config "$CONFIG"; then printf 'Check   : PASS\n'
    else printf 'Check   : FAIL\n'; issues=$((issues + 1)); fi
  else
    printf 'Config  : MISSING (%s)\n' "$CONFIG"; issues=$((issues + 1))
  fi

  hb_cfg="$(read_cfg_key display heartbeat)"; hb_cfg="${hb_cfg:-/run/aoostar-lcd/heartbeat}"
  hb_path="$(resolve_heartbeat_path)"
  if [[ -f "$hb_path" ]]; then
    printf 'Heartbt : OK (%s)\n' "$hb_cfg"
  else
    printf 'Heartbt : missing (%s)\n' "$hb_cfg"
  fi

  if command -v systemctl >/dev/null 2>&1; then
    printf 'Service : enabled=%s active=%s\n' \
      "$(systemctl is-enabled "$SERVICE" 2>/dev/null || printf disabled)" \
      "$(systemctl is-active "$SERVICE" 2>/dev/null || printf inactive)"
  fi
  [[ "$issues" -eq 0 ]]
}

cmd_preview() {
  [[ -x "$BIN" ]] || die "binary not found: $BIN"
  [[ -f "$CONFIG" ]] || die "config not found: $CONFIG"
  local out="${OUT_DIR:-$(mktemp -d /tmp/aoostar-lcd-preview.XXXXXX)}" fix="$FIXTURE"
  if [[ "$DRY_RUN" -eq 1 ]]; then log "[dry-run] preview into $out"; return 0; fi
  if [[ -z "$fix" ]]; then
    mk_tmp; fix="${TMP}/snapshot.json"
    "$BIN" snapshot --config "$CONFIG" > "$fix"
  fi
  mkdir -p "$out"
  "$BIN" preview --config "$CONFIG" --fixture "$fix" --out-dir "$out"
}

cmd_update() {
  require_root
  local active=0 k=""
  command -v systemctl >/dev/null 2>&1 && systemctl is-active --quiet "$SERVICE" 2>/dev/null && active=1
  k="${KIND:-$(read_cfg_key proxmox kind)}"
  install_local_deb
  [[ "$DRY_RUN" -eq 1 ]] && { log "[dry-run] verify [proxmox] support and keep $CONFIG"; return 0; }
  require_proxmox_support "${k:-pve}"
  [[ -f "$CONFIG" ]] && "$BIN" check --config "$CONFIG"
  if [[ "$active" -eq 1 ]] && command -v systemctl >/dev/null 2>&1; then
    service_start_and_verify_heartbeat restart
  fi
  log "updated (config preserved)"
}

cmd_remove() {
  require_root
  if [[ "$DRY_RUN" -eq 1 ]]; then
    log "[dry-run] disable/stop ${SERVICE}, apt-get remove -y aoostar-lcd (preserving $CONFIG and $TOKEN_FILE)"
    return 0
  fi
  if command -v dpkg-query >/dev/null 2>&1 \
    && [[ "$(dpkg-query -W -f='${Status}' aoostar-lcd 2>/dev/null || true)" == "install ok installed" ]]; then
    systemctl disable --now "$SERVICE"
    DEBIAN_FRONTEND=noninteractive apt-get remove -y aoostar-lcd
    log "removed Debian package; preserved ${CONFIG} and ${TOKEN_FILE}"
  else
    die "aoostar-lcd is not installed as a Debian package; leaving unmanaged files (${BIN}) and config untouched"
  fi
}

main() {
  command -v jq >/dev/null 2>&1 || die "missing required tool: jq"
  while [[ $# -gt 0 ]]; do
    case "$1" in
      install|configure|diagnose|preview|update|remove)
        [[ -z "$CMD" ]] || die "unexpected extra command: $1"
        CMD="$1"; shift ;;
      --deb|--kind|--url|--device|--token-file|--ca-file|--config|--fixture|--out-dir)
        [[ $# -ge 2 ]] || die "$1 requires a value"
        case "$1" in
          --deb)        DEB="$2" ;;
          --kind)       KIND="$2"; KIND_SET=1 ;;
          --url)        URL="$2"; URL_SET=1 ;;
          --device)     DEVICE="$2"; DEVICE_SET=1 ;;
          --token-file) TOKEN_FILE="$2"; TOK_SET=1 ;;
          --ca-file)    CA_FILE="$2"; CA_SET=1 ;;
          --config)     CONFIG="$2" ;;
          --fixture)    FIXTURE="$2" ;;
          --out-dir)    OUT_DIR="$2" ;;
        esac
        shift 2 ;;
      --provision-pve-token) PROVISION_PVE=1; TOK_SET=1; shift ;;
      --dry-run)             DRY_RUN=1; shift ;;
      -h|--help)             usage; return 0 ;;
      *) die "unknown argument: $1 (try --help)" ;;
    esac
  done

  case "$CMD" in
    install)   cmd_install ;;
    configure) cmd_configure ;;
    diagnose)  cmd_diagnose ;;
    preview)   cmd_preview ;;
    update)    cmd_update ;;
    remove)    cmd_remove ;;
    "")        usage; return 1 ;;
  esac
}

main "$@"
