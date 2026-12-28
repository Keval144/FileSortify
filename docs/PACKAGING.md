# Packaging & Publishing Blueprint (npm, Arch Linux / AUR, Windows)

FileSortify v2 is designed to ship as a **single native Rust binary per platform**, making distribution clean across GitHub Releases, **npm**, and **Arch Linux (AUR)**.

> **Pre-publish checklist:**
> 1. [x] MIT `LICENSE` committed.
> 2. [x] Verified availability on npm (`filesortify`, `@keval144/filesortify`) and AUR (`filesortify`, `filesortify-bin`) on 2026-12-28.
> 3. [ ] Tag `v0.2.0` so CI builds reproducible archives and `SHA256SUMS.txt`, then fill checksums into `PKGBUILD` / `.SRCINFO`.

---

## 1. GitHub Releases Target Matrix

| Target Triple | Platform | Packaging Use |
| --- | --- | --- |
| `x86_64-unknown-linux-musl` | Linux x64 (static, zero glibc drift) | GitHub Release, AUR `-bin`, npm `linux-x64` |
| `aarch64-unknown-linux-gnu` | Linux ARM64 | GitHub Release, npm `linux-arm64` |
| `x86_64-pc-windows-msvc` | Windows x64 | GitHub Release, npm `win32-x64`, future WinGet/Scoop |
| `aarch64-pc-windows-msvc` | Windows ARM64 | GitHub Release, npm `win32-arm64` |

Publish `SHA256SUMS.txt` alongside every release archive (`.tar.gz` for Linux, `.zip` for Windows).

---

## 2. Publishing to npm (Prebuilt Native Binaries)

Use the standard **optionalDependencies wrapper pattern** (same approach used by `esbuild`, `turbo`, `biome`, `ripgrep` wrappers):
- **Fast install:** npm only downloads the binary for the user's current OS & CPU.
- **No Rust toolchain required** on user machines.
- **No fragile `postinstall` network downloads.**
- Works seamlessly with `npx`, `npm i -g`, `pnpm`, and `bun`.

### Package Layout

```text
npm/
├── filesortify/                      # Main wrapper package (e.g. @keval144/filesortify)
│   ├── package.json                  # declares optionalDependencies + bin entry
│   └── bin/filesortify.js            # tiny resolver that execs the platform binary
├── filesortify-linux-x64/            # os: ["linux"], cpu: ["x64"]
├── filesortify-linux-arm64/          # os: ["linux"], cpu: ["arm64"]
├── filesortify-win32-x64/            # os: ["win32"], cpu: ["x64"]
└── filesortify-win32-arm64/          # os: ["win32"], cpu: ["arm64"]
```

### Example `npm/filesortify/package.json`

```json
{
  "name": "filesortify",
  "version": "0.2.0",
  "description": "Calm, ultra-lightweight automatic file organizer for Linux and Windows",
  "type": "module",
  "license": "MIT",
  "bin": {
    "filesortify": "bin/filesortify.js"
  },
  "optionalDependencies": {
    "@keval144/filesortify-linux-x64": "0.2.0",
    "@keval144/filesortify-linux-arm64": "0.2.0",
    "@keval144/filesortify-win32-x64": "0.2.0",
    "@keval144/filesortify-win32-arm64": "0.2.0"
  }
}
```

### Example `npm/filesortify/bin/filesortify.js`

```js
#!/usr/bin/env node
import { spawnSync } from "node:child_process";
import { createRequire } from "node:module";

const require = createRequire(import.meta.url);
const pkg = `@keval144/filesortify-${process.platform}-${process.arch}`;
const binName = process.platform === "win32" ? "filesortify.exe" : "filesortify";

let binPath;
try {
  binPath = require.resolve(`${pkg}/bin/${binName}`);
} catch {
  console.error(`Unsupported platform or missing optional package: ${pkg}`);
  process.exit(1);
}

const result = spawnSync(binPath, process.argv.slice(2), { stdio: "inherit" });
process.exit(result.status ?? 1);
```

Publish platform packages first, then the main wrapper package (ideally from GitHub Actions with npm trusted publishing / OIDC provenance).

---

## 3. Publishing to Arch Linux (AUR)

Maintain **two** AUR packages following Arch conventions:
1. **`filesortify`** — builds from source using `cargo`.
2. **`filesortify-bin`** — installs the prebuilt `x86_64-unknown-linux-musl` binary from GitHub Releases (fastest install for users).

### Draft `PKGBUILD` (`filesortify-bin`)

```bash
# Maintainer: Keval Kansagra <your-email>
pkgname=filesortify-bin
pkgver=0.2.0
pkgrel=1
pkgdesc='Calm, low-overhead automatic file organizer daemon and CLI'
arch=('x86_64')
url='https://github.com/Keval144/FileSortify'
license=('MIT')
provides=('filesortify')
conflicts=('filesortify')
source=("${pkgname}-${pkgver}.tar.gz::${url}/releases/download/v${pkgver}/filesortify-x86_64-unknown-linux-musl.tar.gz")
sha256sums=('SKIP') # Replace with real checksum before pushing to AUR

package() {
  install -Dm755 "filesortify" "${pkgdir}/usr/bin/filesortify"
  install -Dm644 "LICENSE" "${pkgdir}/usr/share/licenses/${pkgname}/LICENSE"
  install -Dm644 "assets/icon.svg" "${pkgdir}/usr/share/icons/hicolor/scalable/apps/filesortify.svg"
  install -Dm644 "packaging/systemd/filesortify.service" "${pkgdir}/usr/lib/systemd/user/filesortify.service"
  install -Dm644 "packaging/systemd/filesortify.timer" "${pkgdir}/usr/lib/systemd/user/filesortify.timer"
}
```

### Zero-RAM Idle Option: `systemd --user` Timer + Service

Running as a **timer-triggered one-shot** uses **0 MB RAM** between sweeps:

`packaging/systemd/filesortify.service`:
```ini
[Unit]
Description=FileSortify one-shot folder sweep

[Service]
Type=oneshot
ExecStart=/usr/bin/filesortify run
Nice=19
IOSchedulingClass=idle
```

`packaging/systemd/filesortify.timer`:
```ini
[Unit]
Description=Run FileSortify every 7 minutes

[Timer]
OnBootSec=5min
OnUnitActiveSec=7min
AccuracySec=30s
Persistent=false

[Install]
WantedBy=timers.target
```

Users enable it with:
```bash
systemctl --user enable --now filesortify.timer
```

(Or they can run the persistent `hybrid` daemon service if they prefer dirty-set tracking for huge directories.)

Always regenerate `.SRCINFO` before pushing to AUR:
```bash
makepkg --printsrcinfo > .SRCINFO
```

---

## 4. Windows Background Scheduling

For Windows users who want **0 MB idle RAM** without keeping a tray/daemon open:
- `filesortify service install` can register a Windows Task Scheduler job running `filesortify.exe run` every 7 minutes (customizable), with the `"Run whether user is logged on or not"` option disabled (runs cleanly in the user session, no admin rights required).
- Embed `assets/icon.ico` into the Windows executable via `winres` / `embed-resource` in `build.rs`.
