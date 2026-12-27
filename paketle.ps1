# RustMoments.exe ve onu içeren RustMoments-Setup.exe dosyasını üretir.
$ErrorActionPreference = 'Stop'
Set-Location $PSScriptRoot
# Dağıtılan dosyada derleyenin klasör yolları görünmesin (.cargo/config.toml'daki bayrakların yerine geçer)
$env:CARGO_ENCODED_RUSTFLAGS = @(
    '-C', 'target-feature=+crt-static',
    "--remap-path-prefix=$env:USERPROFILE=~",
    "--remap-path-prefix=$env:USERPROFILE\.cargo=cargo",
    "--remap-path-prefix=$PSScriptRoot=rustmoments"
) -join [char]0x1f
cargo build --release --bin RustMoments
if ($LASTEXITCODE) { exit 1 }
$env:RUSTMOMENT_EXE = "$PSScriptRoot\target\release\RustMoments.exe"
cargo build --release --features setup --bin RustMoments-Setup
if ($LASTEXITCODE) { exit 1 }
Copy-Item target\release\RustMoments.exe, target\release\RustMoments-Setup.exe .
Get-Item RustMoments.exe, RustMoments-Setup.exe | Select-Object Name, Length
