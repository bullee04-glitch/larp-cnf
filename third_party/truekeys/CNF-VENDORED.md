# truekeys — vendored copy for CNF builds

This folder is an unmodified copy of the tracked source of
[FiveNine/truekeys](https://github.com/FiveNine/truekeys) **v0.4.3**
(upstream commit `1d36b035eb02370122e69576535d29320b636aef`), vendored into
larp-cnf so CNF builds can build it from source instead of using a release
zip. It is **not** larp-cnf code: the GPL-3.0-only license in `LICENSE`
applies to everything in this folder (see `THIRD-PARTY.md` for exceptions).

Build artefacts (`target/`, `installer/target/`, `out/`) are deliberately not
vendored; this folder's `.gitignore` keeps them out.

## Building for the CNF (larp) host

From this folder (Windows, MSVC toolchain pinned by `rust-toolchain.toml`):

```
python tools/build_icon_library.py
cargo build --release -p truekeys-runtime --features standin --target x86_64-pc-windows-msvc --target-dir target/standin
cd installer
cargo build --release --target x86_64-pc-windows-msvc
```

Then copy `target/standin/x86_64-pc-windows-msvc/release/truekeys_runtime.dll`
(the build.rs of the installer embeds its SHA-256, so build the DLL first) to
`truekeys.dll` beside `truekeys-installer.exe`, and install into the game
folder — plain, no `--vodka`/`--pengvin` flags for the CNF/larp host:

```
truekeys-installer.exe --install <game folder>
truekeys-installer.exe --uninstall <game folder>   # restores the game's files
```

The default `config/truekeys.ini` already fits the CNF host
(`host_pad = ignore`, `[mouse] camera = native`): with truekeys on, the
host's pretend-controller keyboard/mouse input is ignored and keys send the
game's own actions.

Built 2026-12-12 from this vendored source: standin DLL 2,673,152 B
(SHA-256 `00D487C77E06AD886699EC69E05AA31338890014CF757721652CD073767CD08E`),
installer (SHA-256 `EC404CA4AF3DB9BFA04FF47E11599A69B1C4BC4C999E137EDDECC940FB26230F`),
installed into the shared game folder for CNF testing.

Supported game build (SHA-256 `e95020b2fa4a721db3df59fdecf75621730ac559d8835252f6c3b658d5a08993`)
is verified at runtime; the installer refuses other builds.
