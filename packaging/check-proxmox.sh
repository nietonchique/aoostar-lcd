#!/usr/bin/env bash
# Targeted, host-safe test suite for packaging/proxmox.sh.
# Runs bash -n, ShellCheck, and isolated mocked tests with zero host changes.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PROXMOX_SH="${SCRIPT_DIR}/proxmox.sh"
TMP_ROOT="$(mktemp -d)"
trap 'rm -rf "$TMP_ROOT"' EXIT

PASS=0 FAIL=0
pass() { PASS=$((PASS + 1)); printf 'PASS: %s\n' "$1"; }
fail() { FAIL=$((FAIL + 1)); printf 'FAIL: %s\n' "$1" >&2; }
assert_eq() { if [[ "$1" == "$2" ]]; then pass "$3"; else fail "$3 (expected '$1', got '$2')"; fi; }
assert_has() { if [[ "$1" == *"$2"* ]]; then pass "$3"; else fail "$3 (missing '$2')"; fi; }
assert_not() { if [[ "$1" != *"$2"* ]]; then pass "$3"; else fail "$3 (unexpected '$2')"; fi; }
assert_true() { local msg="$1"; shift; if "$@"; then pass "$msg"; else fail "$msg"; fi; }
assert_false() { local msg="$1"; shift; if "$@"; then fail "$msg"; else pass "$msg"; fi; }

make_cert() {
  local out="$1" san="$2"
  if command -v openssl >/dev/null 2>&1; then
    openssl req -x509 -newkey rsa:2048 -nodes -keyout "${out}.key" -out "$out" -days 1 \
      -subj "/CN=test-proxmox" -addext "subjectAltName=${san}" >/dev/null 2>&1
    rm -f "${out}.key"
  else
    printf -- '-----BEGIN CERTIFICATE-----\nMOCK\n-----END CERTIFICATE-----\n' > "$out"
  fi
}

make_bin() {
  local path="$1" ok="$2" logf="$3" fail_flag="${4:-}"
  cat > "$path" <<EOF
#!/usr/bin/env bash
set -euo pipefail
printf 'aoostar-lcd %s\n' "\$*" >> "${logf}"
case "\${1:-}" in
  --version) if [[ "${ok}" == "1" ]]; then echo "aoostar-lcd 1.3.0-dev"; else echo "aoostar-lcd 1.2.0"; fi ;;
  check)
    cfg=""
    while [[ \$# -gt 0 ]]; do if [[ "\$1" == "--config" ]]; then cfg="\$2"; shift 2; else shift; fi; done
    if [[ "${ok}" != "1" ]] && grep -Eq '^[[:space:]]*\[proxmox\]' "\$cfg"; then
      echo "unknown field \`proxmox\`" >&2; exit 1
    fi
    if [[ -n "${fail_flag}" && -f "${fail_flag}" ]] && ! grep -Eq 'node = "probe"' "\$cfg"; then
      echo "simulated check failure" >&2; exit 1
    fi
    echo "config ok"
    ;;
  snapshot) echo '{"taken_at":1700000000}' ;;
  preview)
    out=""
    while [[ \$# -gt 0 ]]; do if [[ "\$1" == "--out-dir" ]]; then out="\$2"; shift 2; else shift; fi; done
    mkdir -p "\$out"; printf 'PNG' > "\$out/home.png"; printf 'PNG' > "\$out/pve.png"
    printf '%s/home.png\n%s/pve.png\n' "\$out" "\$out"
    ;;
esac
EOF
  chmod +x "$path"
}

setup_env() {
  local d="${TMP_ROOT}/$1"
  mkdir -p "$d/bin" "$d/root/dev/serial/by-id" "$d/root/dev/disk/by-id" "$d/root/run/aoostar-lcd" "$d/etc/aoostar-lcd"
  : > "$d/actions.log"
  printf 'update\n' > "$d/hb.mode"
  printf '/run/aoostar-lcd/heartbeat\n' > "$d/hb.rel"

  cat > "$d/bin/systemctl" <<EOF
#!/usr/bin/env bash
printf 'systemctl %s\n' "\$*" >> "$d/actions.log"
update_hb() {
  if [[ "\$(cat "$d/hb.mode" 2>/dev/null || true)" == "update" ]]; then
    local rel; rel="\$(cat "$d/hb.rel")"
    mkdir -p "\$(dirname "$d/root\${rel}")"
    sleep 0.02
    date +%s > "$d/root\${rel}"
  fi
}
case "\${1:-}" in
  is-active)
    if [[ -f "$d/active" ]]; then [[ "\${2:-}" != "--quiet" ]] && echo active; exit 0; fi
    [[ "\${2:-}" != "--quiet" ]] && echo inactive; exit 3 ;;
  is-enabled)
    if [[ -f "$d/enabled" ]]; then echo enabled; exit 0; fi
    echo disabled; exit 1 ;;
  enable)  touch "$d/enabled" "$d/active"; update_hb ;;
  restart) touch "$d/active"; update_hb ;;
  disable) rm -f "$d/enabled" "$d/active" ;;
esac
EOF
  cat > "$d/bin/apt-get" <<EOF
#!/usr/bin/env bash
printf 'apt-get %s\n' "\$*" >> "$d/actions.log"
if [[ "\${1:-}" == "install" && -f "$d/deb-bin" ]]; then
  cp "$d/deb-bin" "$d/aoostar-lcd"; chmod +x "$d/aoostar-lcd"
fi
EOF
  cat > "$d/bin/dpkg" <<'EOF'
#!/usr/bin/env bash
if [[ "${1:-}" == "--print-architecture" ]]; then echo amd64; fi
EOF
  cat > "$d/bin/dpkg-query" <<EOF
#!/usr/bin/env bash
if [[ "\$*" == *"aoostar-lcd"* && -f "$d/installed" && "\$*" == *"Status"* ]]; then
  echo "install ok installed"; exit 0
fi
exit 1
EOF
  cat > "$d/bin/dpkg-deb" <<'EOF'
#!/usr/bin/env bash
awk -F= -v k="$3" '$1 == k { print $2; exit }' "$2"
EOF
  cat > "$d/bin/lsblk" <<'EOF'
#!/usr/bin/env bash
printf '/dev/nvme0n1 disk nvme\n/dev/sda disk sata\n/dev/sdb disk usb\n/dev/loop0 loop\n'
EOF
  cat > "$d/bin/zpool" <<'EOF'
#!/usr/bin/env bash
printf 'rpool\ntank\n'
EOF
  cat > "$d/bin/nvidia-smi" <<'EOF'
#!/usr/bin/env bash
exit 1
EOF
  chmod +x "$d"/bin/*

  touch "$d/root/dev/nvme0n1" "$d/root/dev/sda" "$d/root/dev/sdb" "$d/root/dev/ttyACM0"
  ln -s ../../nvme0n1 "$d/root/dev/disk/by-id/nvme-Samsung_990_PRO"
  ln -s ../../nvme0n1 "$d/root/dev/disk/by-id/nvme-Samsung_990_PRO-part1"
  ln -s ../../nvme0n1 "$d/root/dev/disk/by-id/nvme-eui.001"
  ln -s ../../sda     "$d/root/dev/disk/by-id/ata-WDC_WD180"
  ln -s ../../sda     "$d/root/dev/disk/by-id/wwn-0x500"
  ln -s ../../sdb     "$d/root/dev/disk/by-id/usb-Flash"
  ln -s ../../ttyACM0 "$d/root/dev/serial/by-id/usb-Synwit_USB_Virtual_COM-if00"
  printf '%s' "$d"
}

run_in() {
  local d="$1"; shift
  PATH="$d/bin:$PATH" PROXMOX_LCD_ROOT="$d/root" PROXMOX_LCD_BIN="$d/aoostar-lcd" \
    PROXMOX_LCD_HEARTBEAT_TIMEOUT=1 \
    "$PROXMOX_SH" "$@" --config "$d/etc/aoostar-lcd.toml"
}

expect_failure() {
  local msg="$1"; shift
  if run_in "$@" >/dev/null 2>&1; then fail "$msg"; else pass "$msg"; fi
}

# 1. Static checks
assert_true "bash -n proxmox.sh clean" bash -n "$PROXMOX_SH"
assert_true "bash -n check-proxmox.sh clean" bash -n "${BASH_SOURCE[0]}"
if command -v shellcheck >/dev/null 2>&1; then
  assert_true "shellcheck clean" shellcheck "$PROXMOX_SH" "${BASH_SOURCE[0]}"
fi
assert_false "no DevScripts or insecure TLS flags" \
  grep -Eq 'build\.func|community-scripts|helper-scripts|curl[[:space:]].*([[:space:]]-k([[:space:]]|$)|--insecure)' "$PROXMOX_SH"

# 2. PVE auto-detect, dry-run, --deb gating, dpkg confold, missing token returns nonzero
PVE="$(setup_env pve)"
mkdir -p "$PVE/root/etc/pve/nodes/pve01"
ln -s nodes/pve01 "$PVE/root/etc/pve/local"
make_cert "$PVE/root/etc/pve/pve-root-ca.pem" "DNS:pve01.home.arpa,DNS:pve01,IP:127.0.0.1"
cp "$PVE/root/etc/pve/pve-root-ca.pem" "$PVE/root/etc/pve/local/pve-ssl.pem"
make_bin "$PVE/deb-bin" 1 "$PVE/actions.log" "$PVE/fail-check"
printf 'Package=aoostar-lcd\nArchitecture=amd64\n' > "$PVE/ok.deb"
printf 'Package=aoostar-lcd\nArchitecture=arm64\n' > "$PVE/bad-arch.deb"

DRY_PVE="$(run_in "$PVE" install --deb "$PVE/ok.deb" --dry-run 2>&1)"
assert_has "$DRY_PVE" 'Dpkg::Options::=--force-confold' "install preserves dpkg conffiles"
assert_has "$DRY_PVE" 'language = "auto"' "fresh config uses language=auto"
assert_has "$DRY_PVE" 'device = "/dev/serial/by-id/usb-Synwit_USB_Virtual_COM-if00"' "detects Synwit serial"
assert_has "$DRY_PVE" 'by_id = "/dev/disk/by-id/nvme-Samsung_990_PRO"' "prefers nvme model by-id"
assert_has "$DRY_PVE" 'by_id = "/dev/disk/by-id/ata-WDC_WD180"' "prefers ata by-id"
assert_not "$DRY_PVE" 'usb-Flash' "skips USB disks"
assert_has "$DRY_PVE" 'pools = ["rpool","tank"]' "detects ZFS pools"
assert_has "$DRY_PVE" 'ca_file = "/etc/pve/pve-root-ca.pem"' "detects PVE CA"
assert_true "dry-run writes no files" test ! -e "$PVE/etc/aoostar-lcd.toml"

expect_failure "install requires --deb while unreleased" "$PVE" install
expect_failure "wrong arch .deb rejected" "$PVE" install --deb "$PVE/bad-arch.deb"
expect_failure "plaintext HTTP rejected" "$PVE" configure --url http://pve01:8006 --dry-run

# Missing token returns nonzero with manual setup instructions and does not write live config
MISS_OUT=""
if MISS_OUT="$(run_in "$PVE" install --deb "$PVE/ok.deb" --token-file "$PVE/etc/aoostar-lcd/missing.token" 2>&1)"; then
  fail "missing token should return nonzero"
else
  assert_has "$MISS_OUT" "Manual PVE token setup" "missing token prints instructions and exits nonzero"
  assert_true "missing token leaves live config unwritten" test ! -e "$PVE/etc/aoostar-lcd.toml"
  assert_true "missing token leaves service disabled" test ! -e "$PVE/enabled"
fi

# Old binary without [proxmox] rejected
make_bin "$PVE/deb-bin" 0 "$PVE/actions.log"
expect_failure "old binary without [proxmox] rejected" "$PVE" install --deb "$PVE/ok.deb"

# 3. PBS auto-detect & manual token steps
PBS="$(setup_env pbs)"
mkdir -p "$PBS/root/etc/proxmox-backup"
make_cert "$PBS/root/etc/proxmox-backup/proxy.pem" "DNS:pbs01.local,IP:127.0.0.1"
make_bin "$PBS/aoostar-lcd" 1 "$PBS/actions.log"
DRY_PBS="$(run_in "$PBS" configure --dry-run 2>&1)"
assert_has "$DRY_PBS" 'kind = "pbs"' "PBS auto-detected"
assert_has "$DRY_PBS" 'node = "localhost"' "PBS defaults to node=localhost"
assert_has "$DRY_PBS" ':8007"' "PBS uses port 8007"
assert_has "$DRY_PBS" 'ca_file = "/etc/proxmox-backup/proxy.pem"' "PBS self-signed proxy.pem detected"
PBS_MAN="$(run_in "$PBS" configure --provision-pve-token --dry-run 2>&1)"
assert_has "$PBS_MAN" "proxmox-backup-manager user generate-token" "PBS prints manual token steps"

# 4. Staged validation using merged effective token_file + failed check preservation
make_bin "$PVE/aoostar-lcd" 1 "$PVE/actions.log" "$PVE/fail-check"
printf 'custom@pve!id=secret-keep\n' > "$PVE/etc/custom.token"
chmod 0600 "$PVE/etc/custom.token"
cat > "$PVE/etc/aoostar-lcd.toml" <<EOF
[display]
device = "/dev/serial/by-id/usb-Synwit_OLD"
language = "ru"
page_seconds = 20

[sources.gpu]
enabled = true
device = "GPU-KEEP"

[thresholds]
cpu_temp_c = [80, 90]

[proxmox]
kind = "pve"
node = "pve01"
url = "https://pve01:8006"
token_file = "$PVE/etc/custom.token"
show_stopped = true
EOF
cp "$PVE/etc/aoostar-lcd.toml" "$PVE/orig-live.toml"

# Failed staged check must NOT overwrite live config or create backup
touch "$PVE/fail-check"
expect_failure "failed staged check returns nonzero" "$PVE" configure --url https://pve-bad:8006
assert_true "failed staged check preserves live config verbatim" cmp -s "$PVE/orig-live.toml" "$PVE/etc/aoostar-lcd.toml"
assert_eq "0" "$(find "$PVE/etc" -maxdepth 1 -name 'aoostar-lcd.toml.bak-*' | wc -l)" "failed staged check creates no backup"
rm -f "$PVE/fail-check"

# Configure WITHOUT --token-file validates merged effective token_file ($PVE/etc/custom.token) and merges safely
ln -s ../../ttyACM0 "$PVE/root/dev/serial/by-id/usb-Synwit_NEW"
run_in "$PVE" configure --device /dev/serial/by-id/usb-Synwit_NEW --url https://pve02:8006 >/dev/null
MERGED="$(cat "$PVE/etc/aoostar-lcd.toml")"
assert_has "$MERGED" 'language = "ru"' "merge preserves custom language"
assert_has "$MERGED" 'page_seconds = 20' "merge preserves custom page_seconds"
assert_has "$MERGED" 'cpu_temp_c = [80, 90]' "merge preserves custom thresholds"
assert_has "$MERGED" 'device = "/dev/serial/by-id/usb-Synwit_NEW"' "--device updates [display].device"
assert_has "$MERGED" 'device = "GPU-KEEP"' "--device preserves [sources.gpu].device"
assert_has "$MERGED" 'url = "https://pve02:8006"' "--url updates [proxmox].url"
assert_has "$MERGED" "token_file = \"$PVE/etc/custom.token\"" "merged effective token_file preserved"
assert_has "$MERGED" 'show_stopped = true' "merge preserves extra [proxmox] keys"
assert_eq "1" "$(find "$PVE/etc" -maxdepth 1 -name 'aoostar-lcd.toml.bak-*' | wc -l)" "backup created on valid write"

# 5. Opt-in PVE token provisioning: existing parent dir mode preserved (no chmod /etc!), no-clobber, heartbeat verified
PROV="$(setup_env prov)"
mkdir -p "$PROV/root/etc/pve/nodes/pve01" "$PROV/existing-dir"
chmod 0755 "$PROV/existing-dir"
ln -s nodes/pve01 "$PROV/root/etc/pve/local"
make_cert "$PROV/root/etc/pve/pve-root-ca.pem" "DNS:pve01,IP:127.0.0.1"
cp "$PROV/root/etc/pve/pve-root-ca.pem" "$PROV/root/etc/pve/local/pve-ssl.pem"
make_bin "$PROV/deb-bin" 1 "$PROV/actions.log"
printf 'Package=aoostar-lcd\nArchitecture=amd64\n' > "$PROV/ok.deb"

cat > "$PROV/bin/pveum" <<EOF
#!/usr/bin/env bash
printf 'pveum %s\n' "\$*" >> "$PROV/pveum.log"
case "\$1 \$2 \$3" in
  "user list "*)     cat "$PROV/users.json" ;;
  "acl list "*)      cat "$PROV/acls.json" ;;
  "user token add"*) echo '{"full-tokenid":"aoostar-lcd@pve!lcd","value":"SECRET-9999"}' ;;
esac
EOF
chmod +x "$PROV/bin/pveum"

printf '[{"userid":"aoostar-lcd@pve"}]\n' > "$PROV/users.json"; printf '[]\n' > "$PROV/acls.json"
: > "$PROV/pveum.log"
expect_failure "existing PVE user refused" "$PROV" install --deb "$PROV/ok.deb" --provision-pve-token --token-file "$PROV/existing-dir/proxmox.token"
assert_not "$(cat "$PROV/pveum.log")" "user add" "existing PVE user did not mutate pveum"

printf '[]\n' > "$PROV/users.json"; printf '[{"ugid":"aoostar-lcd@pve!lcd"}]\n' > "$PROV/acls.json"
: > "$PROV/pveum.log"
expect_failure "existing PVE ACL refused" "$PROV" install --deb "$PROV/ok.deb" --provision-pve-token --token-file "$PROV/existing-dir/proxmox.token"
assert_not "$(cat "$PROV/pveum.log")" "user add" "existing PVE ACL did not mutate pveum"

printf '[]\n' > "$PROV/users.json"; printf '[]\n' > "$PROV/acls.json"
: > "$PROV/pveum.log"
OUT_PROV="$(run_in "$PROV" install --deb "$PROV/ok.deb" --provision-pve-token --token-file "$PROV/existing-dir/proxmox.token" 2>&1)"
assert_not "$OUT_PROV" "SECRET-9999" "secret never printed to output"
assert_eq "755" "$(stat -c '%a' "$PROV/existing-dir")" "existing parent directory permissions not modified"
assert_eq "600" "$(stat -c '%a' "$PROV/existing-dir/proxmox.token")" "token file mode is 0600"
assert_eq "aoostar-lcd@pve!lcd=SECRET-9999" "$(cat "$PROV/existing-dir/proxmox.token")" "token format correct"
assert_has "$OUT_PROV" "service heartbeat confirmed (/run/aoostar-lcd/heartbeat)" "install confirms fresh heartbeat"
assert_true "install enables service" test -f "$PROV/enabled"

# 6. Heartbeat timeout (stale heartbeat + missing device actionable message) & custom [display].heartbeat
printf 'stale\n' > "$PROV/hb.mode"
rm -f "$PROV/root/dev/serial/by-id/usb-Synwit_USB_Virtual_COM-if00"
HB_ERR=""
if HB_ERR="$(run_in "$PROV" update --deb "$PROV/ok.deb" 2>&1)"; then
  fail "stale heartbeat should time out nonzero"
else
  assert_has "$HB_ERR" "LCD serial device missing" "heartbeat timeout reports missing device actionably"
  assert_has "$HB_ERR" "--device" "missing device error suggests --device override"
fi

# Custom [display].heartbeat verified on restart
ln -s ../../ttyACM0 "$PROV/root/dev/serial/by-id/usb-Synwit_USB_Virtual_COM-if00"
sed -i '/^\[display\]/a heartbeat = "/run/custom-lcd.hb"' "$PROV/etc/aoostar-lcd.toml"
printf '/run/custom-lcd.hb\n' > "$PROV/hb.rel"
printf 'update\n' > "$PROV/hb.mode"
UPD_OUT="$(run_in "$PROV" update --deb "$PROV/ok.deb" 2>&1)"
assert_has "$UPD_OUT" "service heartbeat confirmed (/run/custom-lcd.hb)" "update verifies custom [display].heartbeat"

# 7. Diagnose uses configured [display].device and explicit --device override
DIAG_OK="$(run_in "$PROV" diagnose 2>&1)"
assert_has "$DIAG_OK" "Check   : PASS" "diagnose passes on healthy setup"
assert_has "$DIAG_OK" "Heartbt : OK (/run/custom-lcd.hb)" "diagnose checks configured heartbeat"
assert_not "$DIAG_OK" "SECRET-9999" "diagnose never leaks secret"

DIAG_OV=""
if DIAG_OV="$(run_in "$PROV" diagnose --device /dev/serial/by-id/usb-Synwit_MISSING 2>&1)"; then
  fail "diagnose should fail on missing --device override"
else
  assert_has "$DIAG_OV" "usb-Synwit_MISSING (missing" "diagnose checks explicit --device override with actionable message"
fi

sed -i 's|usb-Synwit_USB_Virtual_COM-if00|usb-Synwit_CFG_MISSING|' "$PROV/etc/aoostar-lcd.toml"
DIAG_CFG=""
if DIAG_CFG="$(run_in "$PROV" diagnose 2>&1)"; then
  fail "diagnose should fail on missing configured [display].device"
else
  assert_has "$DIAG_CFG" "usb-Synwit_CFG_MISSING (missing" "diagnose uses configured [display].device override"
fi
sed -i 's|usb-Synwit_CFG_MISSING|usb-Synwit_USB_Virtual_COM-if00|' "$PROV/etc/aoostar-lcd.toml"

chmod 0644 "$PROV/existing-dir/proxmox.token"
expect_failure "diagnose rejects 0644 token" "$PROV" diagnose
chmod 0600 "$PROV/existing-dir/proxmox.token"

ln -s "$PROV/existing-dir/proxmox.token" "$PROV/existing-dir/link.token"
expect_failure "configure rejects symlink token" "$PROV" configure --token-file "$PROV/existing-dir/link.token"
rm -f "$PROV/existing-dir/link.token"

# 8. Preview & remove (refuse unmanaged binary removal; dpkg removal preserves config + token)
printf '{"taken_at":1700000000}\n' > "$PROV/fix.json"
run_in "$PROV" preview --fixture "$PROV/fix.json" --out-dir "$PROV/prev" >/dev/null
assert_true "preview renders PNGs" test -f "$PROV/prev/pve.png"

# Non-package remove must NOT delete unmanaged binary
expect_failure "remove refuses non-dpkg unmanaged binary" "$PROV" remove
assert_true "unmanaged binary left untouched" test -f "$PROV/aoostar-lcd"

# Debian package remove preserves config and token file
touch "$PROV/installed"; : > "$PROV/actions.log"
run_in "$PROV" remove --token-file "$PROV/existing-dir/proxmox.token" >/dev/null
assert_has "$(cat "$PROV/actions.log")" "apt-get remove -y aoostar-lcd" "remove uses apt-get remove (not purge)"
assert_true "remove preserves config" test -f "$PROV/etc/aoostar-lcd.toml"
assert_true "remove preserves token file" test -f "$PROV/existing-dir/proxmox.token"

printf '\nSummary: %d passed, %d failed\n' "$PASS" "$FAIL"
[[ "$FAIL" -eq 0 ]]
