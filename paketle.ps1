# RustMoment.exe ve onu içeren RustMoment-Setup.exe dosyasını üretir.
$ErrorActionPreference = 'Stop'
Set-Location $PSScriptRoot
# Dağıtılan dosyada derleyenin klasör yolları görünmesin (.cargo/config.toml'daki bayrakların yerine geçer)
$env:CARGO_ENCODED_RUSTFLAGS = @(
    '-C', 'target-feature=+crt-static',
    "--remap-path-prefix=$env:USERPROFILE=~",
    "--remap-path-prefix=$env:USERPROFILE\.cargo=cargo",
    "--remap-path-prefix=$PSScriptRoot=rustmoment"
) -join [char]0x1f
cargo build --release --bin RustMoment
if ($LASTEXITCODE) { exit 1 }
$env:RUSTMOMENT_EXE = "$PSScriptRoot\target\release\RustMoment.exe"
cargo build --release --features setup --bin RustMoment-Setup
if ($LASTEXITCODE) { exit 1 }
Copy-Item target\release\RustMoment.exe, target\release\RustMoment-Setup.exe .
Get-Item RustMoment.exe, RustMoment-Setup.exe | Select-Object Name, Length
