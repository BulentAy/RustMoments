# RustMoment

Windows için hafif bir oyun klibi programı. Sen oynarken son saniyeleri hazırda tutar. Güzel bir an yaşayınca bir tuşa basarsın, o an klip olur. Sonra klibi kesip düzenler, Discord'da paylaşırsın.

Bu depo, SteelSeries fare ayarları eklenmiş bir forktur; aşağıdaki indirme bağlantıları fare ayarı olmayan [asıl sürüme](https://github.com/LeBlach/RustMoments) gider.

Rust ile yazıldı. Görüntüyü ekran kartının video kodlayıcısı işler, oyun yokken yakalama tamamen durur.

**[İndir: RustMoment-Setup.exe](https://github.com/LeBlach/RustMoment/releases/latest/download/RustMoment-Setup.exe)**

## Neler yapar

- **Oyunu kendisi algılar.** Oyun açılınca kayda hazırlanır, kapanınca durur. İstersen masaüstünü de kaydeder: Kayıt ayarları > **Masaüstünü kayıt al**. **Masaüstü kaydı otomatik açık gelsin** açıksa program her açıldığında, yakalama duraklatılmış olsa bile, masaüstü kaydı başlar.
- **Son anları klip yapar.** Kısayola basınca son 10 saniye ile 10 dakika arası kaydedilir. Uzun kayıt için ayrı bir tuş var. Kısayollar oyunda Ctrl ya da Shift basılıyken de çalışır. Kayıt alınırken saatin yanındaki simgede beyaz nokta görünür.
- **Tepkinden klip alır.** İstersen bağırdığında, güldüğünde ya da sohbet coştuğunda o anı tuşa basmadan kaydeder; her oyunda çalışır. Senin olağan konuşma sesini öğrenir, ses bilgisayarından çıkmaz. Kayıt ayarlarından açılır, duyarlılığı seçilir. Bu klipler "Otomatik" etiketi taşır.
- **Oyun bitince özet gösterir.** O oturumun klipleri küçük bir pencerede açılır: izle, yıldızla, sil, paylaş ya da tek tuşla montaj yap.
- **Sesleri ayrı tutar.** Oyun sesi, sohbet (Discord, TeamSpeak, Mumble) ve mikrofon ayrı kanallardadır. Kayıttan sonra her birini kısabilir ya da kapatabilirsin.
- **Dar çözünürlüğü uzatır.** 4:3 gibi bir çözünürlükte tam ekran oynarken klip, ekranda gördüğün gibi 16:9 kaydedilir. Eski dar kliplere sağ tıklayıp **16:9'a uzat** ile kopya çıkarabilirsin.
- **Klibi düzenler.** Kırpma, bölme, aradan parça silme, yazı ekleme ve 9:16 gibi tuval boyutları. Göstermek istemediğin yerleri resimle ya da düz renk kutuyla kapatabilirsin. Asıl dosya değişmez.
- **Montaj yapar.** Klipler sayfasında **Montaj**'a basıp klipleri seç. Program en hareketli anları bulup sade ya da sinematik biçimde birleştirir. Dosya oluşturmadan önce canlı izler; sahneleri çıkarır, sıralar ya da başka bir anla değiştirirsin. Kırptığın klipler kırptığın hâliyle girer. İstersen müzik eklersin; sahneler vuruşlarına oturur.
- **Discord'da paylaşır.** Klibi istediğin boyuta küçültüp panoya koyar ya da eklediğin kanala doğrudan gönderir.
- **Klipleri düzenli tutar.** Oyuna göre süzme, arama, favoriler. Kesilen klipler ve son izlenen klip listede belli olur.
- **Mikrofonu temizler.** Gürültü azaltma ve ses ayarları içinde gelir.
- **SteelSeries kliplerini aktarır.** SteelSeries Moments'taki klipler oyunları, tarihleri, kırpmaları ve ses ayarlarıyla gelir. Asılları olduğu gibi kalır.
- **SteelSeries faresini ayarlar.** Aerox 3 Wireless için DPI kademeleri, polling hızı ve ışık. SteelSeries GG gerekmez.
- **Kendini günceller.** Yeni sürümler arka planda iner.

## Kurulum

1. [RustMoment-Setup.exe](https://github.com/LeBlach/RustMoment/releases/latest/download/RustMoment-Setup.exe) dosyasını indirip çalıştır.
2. Bir oyun aç ve oynarken **Alt + F10**'a bas.
3. Klibin RustMoment penceresinde görünür.

Windows 10 (2004) ya da daha yenisi gerekir, yönetici izni gerekmez. Program dijital olarak imzalı olmadığı için Windows ilk açılışta "Windows kişisel bilgisayarınızı korudu" uyarısı gösterebilir.

Kayıt servisi arka planda, saatin yanındaki simgede çalışır. Pencereyi kapatsan da kayıt sürer. Tamamen kapatmak için simgeye sağ tıkla. Bilgisayar açılınca kendiliğinden başlar, istemezsen Kayıt ayarlarından kapatabilirsin.

## SteelSeries kliplerini aktarma

Kayıt ayarları > Genel > **Klipleri aktar** > **SteelSeries GG**. Aynı diskteki klipler ek yer kaplamaz, başka diskteyse kopyalanır. Yeniden çalıştırırsan yalnızca yeni klipler gelir. Klibe SteelSeries'te eklenmiş yazılar aktarılmaz.

## Fare ayarları

**Fare** sayfasından açılır; 2.4 GHz alıcı ya da kabloyla çalışır, Bluetooth'ta çalışmaz. DPI ve polling farenin hafızasında kalır. Sabit renkleri fare hatırlamaz; kayıt servisi fare açılınca yeniden gönderir. SteelSeries GG fareye kendi ayarlarını yazdığı için o açıkken buradakiler gönderilmez, kapanınca gönderilir.

Protokol [rivalcfg](https://github.com/flozz/rivalcfg) projesinden alındı.

## Güncelleme

Program açılınca ve 6 saatte bir GitHub'daki son sürüme bakar. Yenisi varsa indirir, SHA-256 özetini doğrular ve yerine koyar.
Arka plan servisi oyun yokken kendiliğinden, pencere ise "Yeniden başlat" deyince yeni sürüme geçer. Kayıt ayarları'ndan kapatılabilir.

## Kısayollar

| Yer | Tuş | İş |
| --- | --- | --- |
| Oyunda | Alt + F10 (değiştirilebilir) | Son saniyeleri klip olarak kaydeder |
| Oyunda | Alt + F9 (değiştirilebilir) | Elle kaydı başlatır / durdurur |
| Her yerde | Kayıt ayarları'ndan atanır | Tüm ekran ile oyunlar arasında geçer |
| Klip listesinde | Ctrl + tık | Klibi montaj için seçer |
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

## Not

RustMoment bağımsız bir projedir. SteelSeries ya da Discord ile bağlantılı değildir, onlar tarafından onaylanmamıştır. Adı geçen markalar sahiplerine aittir.
