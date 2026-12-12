<#
Adds what truekeys needs to a larp-amd source folder:
  - LARP_RETAIL_EXE   run a patched copy (game_truekeys.exe) as the original build
  - LARP_CONTROLS=native   raw mouse for truekeys' camera, keys left to truekeys
  - the arrow keys' extended scan codes

  powershell -ExecutionPolicy Bypass -File larp-amd-truekeys.ps1 [-LarpDir <larp-amd folder>]

Each change is found by the code around it, not by line number, so it works on any recent
larp-amd and on a folder where some of it is already done (those parts are skipped). If a place
can't be found, nothing is written and the script says which one. Line endings are kept.
#>
param([string]$LarpDir = ".")
$ErrorActionPreference = "Stop"

# A pattern from literal code: special characters escaped, any run of spaces / line breaks
# matches any other.
function Pat([string]$code) {
    $parts = ($code.Trim() -split '\s+') | ForEach-Object { [regex]::Escape($_) }
    return ($parts -join '\s+')
}

# One change: in $File, unless $Done is already in it, find $Anchor (literal code) and put $Text
# after it ("after"), before it ("before"), or in its place ("replace").
$changes = @(
    @{ File = "apps/larp/src/run.rs"; What = "LARP_RETAIL_EXE"; Done = 'LARP_RETAIL_EXE'; Mode = "replace";
       Anchor = 'let prepared = larp_loader::prepare(&original)?;';
       Text = @'
let mut prepared = larp_loader::prepare(&original)?;
    // `LARP_RETAIL_EXE=<path>`: the executable run is a patched copy of that retail build (a
    // mod linked in by a patcher, e.g. truekeys: added sections, a new entry point), so the
    // build's checks and hooks go by the retail file's hash. The prepared image keeps its own
    // name.
    if let Some(retail) = std::env::var_os("LARP_RETAIL_EXE").filter(|v| !v.is_empty()) {
        let retail = std::path::PathBuf::from(retail);
        let stock = std::fs::read(&retail).with_context(|| format!("reading {}", retail.display()))?;
        let stock_hash = blake3::hash(&stock);
        anyhow::ensure!(
            larp_game::identify(&stock_hash.to_hex()).is_some(),
            "LARP_RETAIL_EXE is no known build ({})",
            stock_hash.to_hex()
        );
        println!("retail as      {} (LARP_RETAIL_EXE; run file {})", stock_hash.to_hex(), prepared.file_hash.to_hex());
        prepared.original_hash = stock_hash;
    }
'@ },
    @{ File = "crates/larp-loader/src/prepare.rs"; What = "file_hash field"; Done = 'pub file_hash'; Mode = "after";
       Anchor = 'pub original_hash: blake3::Hash,';
       Text = @'

    /// BLAKE3 of the bytes this image was made from; names the patched copy. Differs from
    /// `original_hash` when a patched copy of a retail build runs as that build
    /// (`LARP_RETAIL_EXE`).
    pub file_hash: blake3::Hash,
'@ },
    @{ File = "crates/larp-loader/src/prepare.rs"; What = "image file name"; Done = '&self.file_hash.to_hex()'; Mode = "replace";
       Anchor = 'format!("larp-image-{}.dll", &self.original_hash.to_hex()[..16])';
       Text = 'format!("larp-image-{}.dll", &self.file_hash.to_hex()[..16])' },
    @{ File = "crates/larp-loader/src/prepare.rs"; What = "file_hash value"; Done = 'file_hash: blake3::hash(original)'; Mode = "after";
       Anchor = 'original_hash: blake3::hash(original),';
       Text = @'

        file_hash: blake3::hash(original),
'@ },
    @{ File = "crates/larp-hle/src/modules/gameinput.rs"; What = "native stand-in pad"; Done = 'mouse::native_controls()'; Mode = "after";
       Anchor = 'fn fallback(keys: &[KeyState]) -> PadState {';
       Text = @'

    if mouse::native_controls() {
        return mouse::native_pad(keys);
    }
'@ },
    @{ File = "crates/larp-hle/src/modules/gameinput.rs"; What = "extended scan codes (use)"; Done = 'extended_scan(vk,'; Mode = "replace";
       Anchor = 'scan_code: unsafe { MapVirtualKeyW(u32::from(vk), MAPVK_VK_TO_VSC_EX) },';
       Text = 'scan_code: extended_scan(vk, unsafe { MapVirtualKeyW(u32::from(vk), MAPVK_VK_TO_VSC_EX) }),' },
    @{ File = "crates/larp-hle/src/modules/gameinput.rs"; What = "extended scan codes (function)"; Done = 'fn extended_scan'; Mode = "before";
       Anchor = '/// The foreground window is one of ours';
       Text = @'
/// The extended keys' scan codes (0xE0xx). Wine's `MapVirtualKeyW(.., MAPVK_VK_TO_VSC_EX)`
    /// leaves the 0xE0 off, so the title took the arrows, Page Up / Down, Home, End, Insert and
    /// Delete for the numpad keys with the same code (Page Up came in as Num 9, the arrows as
    /// Num 8 / 2 / 4 / 6).
    fn extended_scan(vk: u8, mapped: u32) -> u32 {
        let code = match vk {
            0x21 => 0xE049, // Page Up
            0x22 => 0xE051, // Page Down
            0x23 => 0xE04F, // End
            0x24 => 0xE047, // Home
            0x25 => 0xE04B, // Left
            0x26 => 0xE048, // Up
            0x27 => 0xE04D, // Right
            0x28 => 0xE050, // Down
            0x2D => 0xE052, // Insert
            0x2E => 0xE053, // Delete
            0x5B => 0xE05B, // left Windows
            0x5C => 0xE05C, // right Windows
            0x5D => 0xE05D, // menu
            0x6F => 0xE035, // numpad /
            0xA3 => 0xE01D, // right Ctrl
            0xA5 => 0xE038, // right Alt
            _ => return mapped,
        };
        if mapped & 0xFF00 == 0 { code } else { mapped }
    }


'@ },
    @{ File = "crates/larp-hle/src/modules/gameinput/mouse.rs"; What = "Native controls mode"; Done = 'Native,'; Mode = "replace";
       Anchor = "pub enum ControlsMode {`n    Auto,`n    Mnk,`n    Pad,";
       Text = @'
pub enum ControlsMode {
    Auto,
    Mnk,
    Pad,
    /// `LARP_CONTROLS=native`: a mod binds keys to the title's own actions (e.g. truekeys).
    /// The mouse is captured and read raw (for the mod's camera) as in `mnk`, but neither keys
    /// nor mouse press the pad, except the few keys of [`native_pad`] for the screens before
    /// the mod runs.
    Native,
'@ },
    @{ File = "crates/larp-hle/src/modules/gameinput/mouse.rs"; What = "LARP_CONTROLS=native"; Done = '=> ControlsMode::Native'; Mode = "after";
       Anchor = '"pad" | "controller" | "gamepad" => ControlsMode::Pad,';
       Text = @'

            "native" | "actions" => ControlsMode::Native,
'@ },
    @{ File = "crates/larp-hle/src/modules/gameinput/mouse.rs"; What = "native stand-in pad (function)"; Done = 'fn native_pad'; Mode = "after";
       Anchor = "pub fn mnk_enabled() -> bool {`n    controls_mode() != ControlsMode::Pad`n}";
       Text = @'


/// The keys bound to the title's actions by a mod ([`ControlsMode::Native`]).
pub fn native_controls() -> bool {
    controls_mode() == ControlsMode::Native
}

/// The stand-in pad in [`ControlsMode::Native`]: Enter = A, Backspace = B, Y = Y and the arrows
/// = the D-pad, for start-up screens and menus before the mod runs (it ignores these pad
/// buttons while it handles their keys itself); nothing else, no sticks, no triggers.
pub(super) fn native_pad(keys: &[KeyState]) -> PadState {
    const KEYS: [(u8, u32); 7] = [(0x0D, A), (0x08, B), (b'Y', Y), (0x26, UP), (0x28, DOWN), (0x25, LEFT), (0x27, RIGHT)];
    PadState {
        buttons: KEYS.iter().filter(|(vk, _)| key_held(keys, *vk)).fold(0, |all, (_, bit)| all | bit),
        ..PadState::default()
    }
}
'@ }
)

$root = (Resolve-Path $LarpDir).Path
if (-not (Test-Path (Join-Path $root "crates/larp-hle/src/modules/gameinput/mouse.rs"))) {
    Write-Host "Not a larp-amd source folder: $root" -ForegroundColor Red
    Write-Host "Run this from the larp-amd folder, or pass -LarpDir <folder>."
    exit 1
}

$files = @{}      # path -> @{ Text; Crlf }
$failed = @()
foreach ($c in $changes) {
    $path = Join-Path $root $c.File
    if (-not $files.ContainsKey($path)) {
        $raw = [IO.File]::ReadAllText($path)
        $files[$path] = @{ Text = $raw.Replace("`r`n", "`n"); Crlf = $raw.Contains("`r`n"); Changed = $false }
    }
    $f = $files[$path]
    if ($f.Text.Contains($c.Done)) {
        Write-Host ("  already there   {0}  ({1})" -f $c.What, $c.File)
        continue
    }
    $m = [regex]::Matches($f.Text, (Pat $c.Anchor))
    if ($m.Count -ne 1) {
        $why = if ($m.Count -eq 0) { "its place wasn't found" } else { "its place was found $($m.Count) times" }
        Write-Host ("  NOT ADDED       {0}  ({1}): {2}" -f $c.What, $c.File, $why) -ForegroundColor Red
        $failed += $c.What
        continue
    }
    $hit = $m[0]
    $text = $c.Text.Replace("`r`n", "`n")
    switch ($c.Mode) {
        "after"   { $new = $f.Text.Substring(0, $hit.Index + $hit.Length) + $text.TrimEnd("`n").Insert(0, "") + $f.Text.Substring($hit.Index + $hit.Length) }
        "before"  { $new = $f.Text.Substring(0, $hit.Index) + $text + $f.Text.Substring($hit.Index) }
        "replace" { $new = $f.Text.Substring(0, $hit.Index) + $text.TrimEnd("`n") + $f.Text.Substring($hit.Index + $hit.Length) }
    }
    $f.Text = $new
    $f.Changed = $true
    Write-Host ("  added           {0}  ({1})" -f $c.What, $c.File) -ForegroundColor Green
}

if ($failed.Count -gt 0) {
    Write-Host ""
    Write-Host "Nothing was written: $($failed.Count) change(s) couldn't be placed." -ForegroundColor Red
    Write-Host "This larp-amd differs from the versions this script knows. Include this output and"
    Write-Host "'git describe --tags --always' when asking for help."
    exit 1
}

$utf8 = New-Object System.Text.UTF8Encoding($false)
foreach ($path in $files.Keys) {
    $f = $files[$path]
    if (-not $f.Changed) { continue }
    $out = $f.Text
    if ($f.Crlf) { $out = $out.Replace("`n", "`r`n") }
    [IO.File]::WriteAllText($path, $out, $utf8)
}
Write-Host ""
Write-Host "Done. Build larp-amd as its README says, then set LARP_RETAIL_EXE, LARP_CONTROLS=native" -ForegroundColor Green
Write-Host "and LARP_PROMPTS=xbox before starting it (see the truekeys README)."
