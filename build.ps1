# Builds dist\ScrollSnap.exe, or with -Share an installer to give to someone else:
# dist\ScrollSnap Setup.exe, and the same in dist\ScrollSnap.zip with a short read me.
# Needs Rust (rustup.rs) and the Visual Studio C++ build tools.
param([switch]$Test, [switch]$Share)
Set-Location $PSScriptRoot
$cargo = Get-Command cargo -ErrorAction SilentlyContinue | Select-Object -ExpandProperty Source
if (-not $cargo) { $cargo = "$env:USERPROFILE\.cargo\bin\cargo.exe" }

# The C runtime goes inside the program, so it starts on a PC without the Visual C++ files, and
# the folders it was built in are left out of it.
$env:CARGO_ENCODED_RUSTFLAGS = @(
    '-Ctarget-feature=+crt-static'
    "--remap-path-prefix=$env:USERPROFILE=~"
    "--remap-path-prefix=$PSScriptRoot=scroll-snap"
) -join [char]0x1f
try {
    if ($Test) { & $cargo test; if ($LASTEXITCODE) { exit 1 } }
    & $cargo build --release
    if ($LASTEXITCODE) { exit 1 }
    if ($Share) {
        Copy-Item target\release\ScrollSnap.exe target\payload.exe -ErrorAction Stop
        & $cargo build --release --features setup --target-dir target\setup
        if ($LASTEXITCODE) { exit 1 }
    }
} finally { Remove-Item Env:CARGO_ENCODED_RUSTFLAGS }

New-Item -ItemType Directory -Force dist | Out-Null
if ($Share) {
    Copy-Item target\setup\release\ScrollSnap.exe 'dist\ScrollSnap Setup.exe' -ErrorAction Stop
    Compress-Archive 'dist\ScrollSnap Setup.exe', 'res\Read me.txt' dist\ScrollSnap.zip -Force -ErrorAction Stop
    Write-Host "Built dist\ScrollSnap Setup.exe and dist\ScrollSnap.zip"
} else {
    Copy-Item target\release\ScrollSnap.exe dist\ -ErrorAction Stop
    Write-Host "Built dist\ScrollSnap.exe"
}
