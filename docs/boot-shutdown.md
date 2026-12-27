# Boot, USB reconnect and shutdown

The [systemd unit](../dist/aoostar-lcd.service) starts after local filesystems are ready if `/etc/aoostar-lcd.toml` exists. It can start before Docker or the USB panel appears.

## Startup

STARTUP shows service progress and uptime until all watched services are active or host uptime reaches `services.startup_window_secs` (default 600 s). Service alarms wait during startup. Hardware alarms can take over immediately.

## USB reconnect

If the panel is missing or a write fails, the daemon retries after 1, 2, 4 seconds and so on, up to `display.reconnect_max_secs` (default 30 s). The first frame after reconnect refreshes the entire display.

The heartbeat at `/run/aoostar-lcd/heartbeat` advances only after a successful frame. If it stops, check `display.device` and `journalctl -u aoostar-lcd.service`.

## Power transitions

The service releases the serial port before `ExecStopPost` runs `aoostar-lcd shutdown`. With the systemd source enabled, the active power job determines the display.

| Event | Panel behaviour |
|---|---|
| Manual stop or restart | Switches off immediately |
| Poweroff or halt | Shows SHUTDOWN, then switches off |
| Reboot or kexec | Shows REBOOT and keeps the final frame until boot |

Only `inactive` and `failed` count as stopped. Failed units appear in red. A failed poll keeps the last known state. Tracking ends on a fresh sample with no pending units or at the `--max-secs` deadline (default 80 s).

With only Docker enabled, the hook tracks running containers until zero or the deadline, then switches off. With both sources disabled, it switches off immediately.
