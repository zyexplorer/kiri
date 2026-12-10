# kiri-win setup: page ⇄ host protocol

The first-run setup page (`setup.html`, Windows only) talks to kiri-win the
way the main page does: it sends JSON strings with
`window.webkit.messageHandlers.kiri.postMessage(JSON.stringify({cmd, ...}))`
(kiri-win's shim forwards that to WebView2) and receives state with
`window.kiri.on(event)`.

## Page → host

| cmd | fields | when |
|---|---|---|
| `setup-ready` | | the page has loaded; the host answers with the current `setup` state |
| `setup-install-wsl` | | Welcome → "Install WSL" |
| `setup-restart` | | Restart → "Restart now" |
| `setup-later` | | Restart → "Restart later" (hides the window to the tray) |
| `setup-choose` | `value`: `"kiri"` or `"ubuntu"` | Choose a Linux → the primary button |
| `setup-browse-wsl-root` | | Choose a Linux → "Browse…" for the Linux disk folder (`wsl --import` parent; images/containers live in `ext4.vhdx` under it) |
| `setup-switch` | `value`: `"kiri"` | while Ubuntu downloads → "Use Kiri Linux instead" |
| `setup-cancel` | | any progress screen → "Cancel" (back to the step's start) |
| `setup-retry` | | error → "Try again" |
| `setup-skip-test` | | engine step → "Skip for now" while the alpine test is running or after it errors (continues to Docker tools; for offline / mainland China installs that already have a local image or will pull later). Works during a hung Hub pull, not only after failure. |
| `setup-use-local` | `which`: `"wsl"`, `"ubuntu"`, or `"kiri"` (optional; inferred from the current step) | Welcome → "I already have the installer…"; Choose / Kiri Linux → "I already have Kiri Linux…" / "Use a local file…"; Ubuntu download → local `.wsl`; error → "Use a local file…" (WSL/Ubuntu: SHA-256 of the pin; Kiri Linux: soft-check gzip ≥ 1 MB into `downloads/kiri-linux.tar.gz`, then continues the step) |
| `setup-default` | `value`: bool | Docker tools → "Make Kiri the default for docker" checkbox |
| `setup-build` | `value`: `"docker"` or `"kiri"` | Docker tools → Builds (shown only with another engine and Kiri not made docker's default): "Keep building with Docker" / "Build with Kiri" |
| `setup-autostart` | `value`: bool | Ready → "Start Kiri when I sign in" |
| `setup-open` | | Ready → "Open Kiri" (the main window replaces setup) |
| `setup-quit` | | Welcome → "Quit" |
| `copy` | `value`: text | Ready → "Copy" |
| `open` | `name`: https URL | "What is WSL?", the pinned WSL MSI / Ubuntu `.wsl` download, and the personal China WSL mirror page (`urls.wslAlt`) |

## Host → page

One event type, sent whenever anything changes (at most ~10 a second):

```json
{
  "type": "setup",
  "step": "welcome" | "wsl" | "restart" | "choose" | "linux" | "engine" | "tools" | "ready",
  "linux": "kiri" | "ubuntu" | null,
  "sizes": {"wsl": 367575040, "ubuntu": 418495746, "kiri": 9000000},
  "urls": {"wsl": "https://github.com/microsoft/WSL/releases/download/3.0.3/wsl.3.0.3.0.x64.msi", "ubuntu": "https://releases.ubuntu.com/…", "wslAlt": "https://docsys.tongluegroup.com:9090/DocSystem/web/project.html?vid=1&shareId=236494149"},
  "existingUbuntu": false,
  "otherDocker": false,
  "otherEngine": null | "Docker Desktop",
  "makeDefault": true,
  "buildKiri": true,
  "autostart": true,
  "wslRoot": "D:\\kiri-wsl",
  "progress": {"pct": 58, "done": 224395264, "total": 367575040, "rate": 19084083, "eta": 9, "label": "Downloading WSL 3.0.3 from Microsoft"} | null,
  "tasks": [{"label": "Download WSL", "state": "done" | "active" | "todo" | "error", "detail": "214 / 368 MB"}],
  "log": ["kiri daemon: ready in 33 ms"],
  "error": null | "text"
}
```

- `step` picks the screen (variant A of the design canvas): welcome = A1,
  wsl = A2, restart = A3, choose = A4, linux = A5 (kiri) / A5b (ubuntu),
  engine = A6, tools = A7, ready = A8.
- `progress.done`/`total` are bytes when downloading (show "214 of 368 MB",
  rate as MB/s, eta in seconds); `total` null means an unsized step (show
  the percentage only, or an indeterminate bar when `pct` is null).
- `error`: shown on the current step's screen with "Try again" (`setup-retry`).
- The left rail derives from `step`: steps before it done, it current, after it to do.
