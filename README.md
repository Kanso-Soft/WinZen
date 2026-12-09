# WinZen

WinZen puts Windows recovery actions next to the system metrics you actually check when something hangs. Keep an eye on memory pressure and your active power plan. If the shell freezes, audio drops out, or a modifier key sticks after Alt+Tab, trigger the reset you need on its own or wire selected actions to a global shortcut.

[Download WinZen for Windows](https://github.com/Kanso-Soft/WinZen/releases/latest).

![WinZen 1.0.2 showing the English system overview and recovery panel](docs/screenshots/overview.jpg)

## Tweaks, privacy, and profiles

Inspect active tweaks and 113 privacy policies before touching the registry or services. Before applying a batch, you can create a Windows restore point right inside the app, then save your selected switches as a reusable JSON profile.

WinZen also handles power plan tuning, AppX package removal, and per-app Hybrid P/E-core CPU affinity limits from the same window. Its optional AI Workspace supports Gemini, OpenAI-compatible, and Anthropic-compatible endpoints with keys stored per endpoint via Windows DPAPI.

Monitoring and profile previews run unprivileged; system modifications require administrator access.

## Build on Windows

Install Rust, MSVC Build Tools, Node.js, and the Tauri 2 CLI:

```powershell
npm ci
cargo tauri build --bundles nsis
```

Verify frontend contracts and backend logic with `python tools/test_suite.py` and `cargo test --manifest-path src-tauri/Cargo.toml`.

## License

See [the WinZen EULA](LICENSE). The privacy-policy catalog and compatibility routines include material derived from O&O ShutUp10. The WinZen EULA covers WinZen's original work. See [O&O's terms](https://www.oo-software.com/en/shutup10/support) for O&O ShutUp10.
