# RustMoment

Oyun klibi kaydeden ve düzenleyen küçük bir Windows programı.

## Kurulum

[Son sürümden](https://github.com/LeBlach/RustMoment/releases/latest) `RustMoment-Setup.exe` dosyasını indirip çalıştır. Windows 10 (2004) ya da daha yenisi gerekir, yönetici izni gerekmez.

Kayıt servisi arka planda (saat yanındaki simge) çalışır; pencereyi kapatsan da kayıt sürer.
Tamamen kapatmak için simgeye sağ tıkla.

## Güncelleme

Program açılınca ve 6 saatte bir GitHub'daki son sürüme bakar. Yenisi varsa indirir, SHA-256 özetini doğrular ve yerine koyar.
Arka plan servisi oyun yokken kendiliğinden, pencere ise "Yeniden başlat" deyince yeni sürüme geçer. Kayıt ayarları'ndan kapatılabilir.

## Kısayollar

| Yer | Tuş | İş |
| --- | --- | --- |
| Oyunda | Ayarlardaki klip tuşu | Son saniyeleri klip olarak kaydeder |
| Oyunda | Ayarlardaki kayıt tuşu | Elle kaydı başlatır / durdurur |
| Klip listesinde | Orta tuş | Fareyle kaydırır; yeniden basınca durur |
| Klipte | Esc | Klibi kapatır |
| Klipte | Page Up / Page Down | Önceki / sonraki klip |
| Klipte | Boşluk | Oynat / duraklat |
| Klipte | ↑ / ↓, M | İzleme sesini aç, kıs / kapat |
| Açılan pencerede | Boşluk | Onaylar (Sil, Paylaş, Dışa aktar) |
| Klipte | S, Delete | Böl, seçili parçayı sil |
| Klipte | Ctrl+Z, Ctrl+Y | Geri al, yinele |
| Klipte | F | Tam ekran |

## Ses kanalları

Klipte dört kanal bulunur: Karışım (oynatıcıların çaldığı), Ses (oyun), Sohbet (Discord, TeamSpeak, Mumble) ve Mikrofon.

## Dosyalar

- Klipler: `Videolar\RustMoment`
- Ayarlar ve günlükler: `%APPDATA%\RustMoment`

## Derleme

    cargo build --release

Yeni sürüm yayımlamak: `Cargo.toml` içindeki sürümü yükselt, commit'le, `yayinla.ps1` çalıştır.

Arkadaşlara gönderilecek kurulum dosyası (`RustMoment-Setup.exe`): `paketle.ps1`

Arayüz denemeleri için: `cargo build --profile fast --features uitest`
(`RUSTMOMENT_HOME` ayrı bir veri klasörü, `RUSTMOMENT_BACKGROUND=1` gizli pencere kullanır.)
