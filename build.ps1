# Builds dist\Mokashot.exe, or with -Share an installer to give to someone else:
# dist\Mokashot Setup.exe, and the same in dist\Mokashot.zip with a short read me.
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
    "--remap-path-prefix=$PSScriptRoot=mokashot"
) -join [char]0x1f
try {
    if ($Test) { & $cargo test; if ($LASTEXITCODE) { exit 1 } }
    & $cargo build --release
    if ($LASTEXITCODE) { exit 1 }
    if ($Share) {
        Copy-Item target\release\Mokashot.exe target\payload.exe -ErrorAction Stop
        & $cargo build --release --features setup --target-dir target\setup
        if ($LASTEXITCODE) { exit 1 }
    }
} finally { Remove-Item Env:CARGO_ENCODED_RUSTFLAGS }

New-Item -ItemType Directory -Force dist | Out-Null
if ($Share) {
    Copy-Item target\setup\release\Mokashot.exe 'dist\Mokashot Setup.exe' -ErrorAction Stop
    Compress-Archive 'dist\Mokashot Setup.exe', 'res\Read me.txt' dist\Mokashot.zip -Force -ErrorAction Stop
    Write-Host "Built dist\Mokashot Setup.exe and dist\Mokashot.zip"
} else {
    Copy-Item target\release\Mokashot.exe dist\ -ErrorAction Stop
    Write-Host "Built dist\Mokashot.exe"
}
