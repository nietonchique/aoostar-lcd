# Contributing

See the [license overview](README.md#license) for the terms that apply to
the application, driver and fonts.

## Adding a translation

The panel speaks TOML. Copy `i18n/en.toml`, translate the values, name the
file with your language code:

```bash
cp i18n/en.toml i18n/xx.toml   # xx = your ISO 639-1 code
```

Key points:

- Use `plural_family = "en"` for singular at 1, `"hy"` for singular at 0 and 1,
  `"ru"` for one/few/many or `"none"` to use `other` for every count.
- `[details]` and `[subjects]` are optional: collector messages pass through
  in English when a key is missing.
- Missing UI keys fall back to English — a partial translation is still
  useful.
- CJK text renders via subset Noto Sans SC/KR fonts; new codepoints outside
  the existing subsets will show as tofu until the fonts are regenerated
  (`fonttools varLib.instancer` + `subset`, see `crates/aoostar-lcd/fonts/`).

To preview a translation before rebuilding, point `i18n_dir` at your local tables.
Replace `xx` with the language code.

```bash
profile=$(mktemp)
printf '[display]\ndevice = "/dev/null"\nlanguage = "xx"\ni18n_dir = "%s/i18n"\n' "$PWD" > "$profile"
cargo run -p aoostar-lcd -- preview \
  --config "$profile" \
  --fixture crates/aoostar-lcd/fixtures/busy.json \
  --out-dir /tmp/lcd
```

## Development workflow

```bash
cargo fmt --all --check         # formatting
cargo clippy --workspace --all-targets -- -D warnings  # linting
cargo test --workspace          # 100+ tests including pixel-level layout checks
```

All three run in CI on every push and PR.

## Reporting bugs

Open an issue with:
- what you saw (screenshot if it's a rendering bug)
- what you expected
- your config (redact serial numbers / IPs)
- `aoostar-lcd check --config /etc/aoostar-lcd.toml` output
