# Yeni sürüm yayımlar: Cargo.toml'daki sürümü yükselt, commit'le, sonra bunu çalıştır.
# Programı kullanan herkes yeni sürümü kendiliğinden alır (src/update.rs).
param([string]$Notlar = '')
$ErrorActionPreference = 'Stop'
Set-Location $PSScriptRoot
$repo = 'BulentAy/RustMoments'
$v = [regex]::Match((Get-Content Cargo.toml -Raw), '(?m)^version = "(\d+\.\d+\.\d+)"').Groups[1].Value
if (!$v) { throw 'Cargo.toml içinde sürüm bulunamadı' }
# Asıl deponun etiketleriyle karışmasın
$etiket = "v$v-fork"
if (git status --porcelain) { throw 'Önce değişiklikleri commit et' }
if (gh release list --repo $repo --json tagName --jq '.[].tagName' | Where-Object { $_ -eq $etiket }) { throw "v$v zaten yayımlanmış; Cargo.toml'daki sürümü yükselt" }
cargo test --lib
if ($LASTEXITCODE) { throw 'Testler geçmedi' }
& "$PSScriptRoot\paketle.ps1"
if ($LASTEXITCODE) { throw 'Derleme olmadı' }
$exe = Get-Item RustMoments.exe
$bilgi = @{ version = $v; sha256 = (Get-FileHash $exe -Algorithm SHA256).Hash.ToLower(); size = $exe.Length } | ConvertTo-Json -Compress
# PowerShell 5.1'in eklediği BOM olmadan
[IO.File]::WriteAllText("$PSScriptRoot\target\surum.json", $bilgi)
git push origin HEAD
if ($LASTEXITCODE) { throw 'Kod yüklenemedi' }
if (!$Notlar) { $Notlar = "RustMoments $v" }
# 0.7.0 ve öncesi güncellemeyi eski adla arar, önceden paylaşılan kurulum bağlantısı da öyle:
# bu iki dosya her sürümde bulunmalı, yoksa eski kopyalar bir daha güncellenemez.
$eski = "$PSScriptRoot\target\eski-ad"
New-Item -ItemType Directory -Force $eski | Out-Null
Copy-Item RustMoments.exe "$eski\RustMoment.exe"
Copy-Item RustMoments-Setup.exe "$eski\RustMoment-Setup.exe"
# Dosyalar eksiksiz yüklenene dek taslak kalır; yarım sürüm kimseye gitmez
gh release create $etiket --repo $repo --target (git rev-parse HEAD) --title "RustMoments $v" --notes $Notlar --draft RustMoments-Setup.exe RustMoments.exe target\surum.json "$eski\RustMoment.exe" "$eski\RustMoment-Setup.exe"
if ($LASTEXITCODE) { throw 'Sürüm yüklenemedi' }
gh release edit $etiket --repo $repo --draft=false --latest
if ($LASTEXITCODE) { throw 'Sürüm yayımlanamadı' }
