//! Paylaş / dışa aktar / yeniden adlandır / sil pencereleri.
use super::app::{share_dir, App, Pick};
use super::theme::*;
use crate::config::{Codec, Webhook};
use crate::discord;
use crate::media::export::{export, Edit, Opts};
use crate::media::mp4::probe;
use crate::util::{fmt_size, fmt_time, sanitize, unique_path, Res};
use crate::steelseries::{self, Found};
use egui::*;
use std::path::{Path, PathBuf};
use windows::core::HSTRING;
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::*;
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::*;

pub struct Share {
    pub path: PathBuf,
    pub name: String,
    /// `None`: dosya olduğu gibi gider
    pub edit: Option<Edit>,
    /// Düzenleme yok; yalnızca ayrı ses kanalları birleştirilecek
    pub join: bool,
    pub dur: f64,
    /// Sıkıştırılmadan paylaşılırsa yaklaşık boyut
    pub size: u64,
    /// 0 = pano, 1.. = webhook
    pub target: usize,
    pub message: String,
}

pub struct Export {
    pub path: PathBuf,
    pub edit: Edit,
    pub name: String,
    pub height: u32,
    pub fps: u32,
    pub mbps: f32,
    pub hevc: bool,
    pub stems: bool,
}

pub enum Dialog {
    Share(Share),
    Export(Export),
    Rename { path: PathBuf, name: String },
    Delete(PathBuf),
    Webhook { name: String, url: String, err: String },
    /// Hangi programdan aktarılacağı
    Sources,
    /// SteelSeries kliplerini aktar
    Import(Option<Found>),
}

/// Klasör, .exe ya da resim seçtirir (kendi iş parçacığında çağrılır).
pub fn file_dialog(owner: isize, what: Pick) -> Option<PathBuf> {
    // Denemelerde kullanıcının ekranında pencere açılmaz
    let test = if what == Pick::Music { "RUSTMOMENT_MUSIC" } else { "RUSTMOMENT_IMAGE" };
    if let Some(p) = std::env::var_os(test).filter(|_| cfg!(feature = "uitest") && matches!(what, Pick::Image | Pick::Music)) {
        return Some(p.into());
    }
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let d: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_ALL).ok()?;
        if what == Pick::ClipsDir {
            d.SetOptions(d.GetOptions().ok()? | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM).ok()?;
        } else {
            use windows::core::w;
            let (name, spec) = match what {
                Pick::Image => (w!("Resim"), w!("*.png;*.jpg;*.jpeg;*.bmp;*.gif;*.webp")),
                Pick::Music => (w!("Müzik"), w!("*.mp3;*.wav;*.m4a;*.aac;*.flac;*.wma;*.mp4")),
                _ => (w!("Uygulama"), w!("*.exe")),
            };
            d.SetFileTypes(&[COMDLG_FILTERSPEC { pszName: name, pszSpec: spec }]).ok()?;
        }
        d.Show(Some(HWND(owner as _))).ok()?;
        let p = d.GetResult().ok()?.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as _));
        s.map(PathBuf::from)
    }
}

fn recycle(p: &Path) -> Res<()> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let go = || -> windows::core::Result<bool> {
            let op: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_ALL)?;
            op.SetOperationFlags(FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_SILENT | FOF_NOERRORUI | FOFX_RECYCLEONDELETE)?;
            // Kabuk düz bölü işaretini kabul etmez
            let i: IShellItem = SHCreateItemFromParsingName(&HSTRING::from(p.to_string_lossy().replace('/', "\\")), None)?;
            op.DeleteItem(&i, None)?;
            op.PerformOperations()?;
            Ok(!op.GetAnyOperationsAborted()?.as_bool())
        };
        match go() {
            Ok(true) => Ok(()),
            Ok(false) => Err("silme iptal edildi".into()),
            Err(e) => Err(e.message()),
        }
    }
}

impl App {
    pub fn dialogs(&mut self, ctx: &Context) {
        let Some(mut d) = self.dialog.take() else {
            self.dialog_at = None;
            return;
        };
        let mut keep = true;
        let kind = std::mem::discriminant(&d);
        let at = match self.dialog_at {
            Some((k, at)) if k == kind => at,
            _ => std::time::Instant::now(),
        };
        self.dialog_at = Some((kind, at));
        let t = ease(ctx, at, 0.0, 0.26);
        let area = Modal::default_area(Id::new("pencere")).anchor(Align2::CENTER_CENTER, vec2(0.0, 28.0 * (1.0 - t)));
        let m = Modal::new(Id::new("pencere")).area(area).frame(Frame::NONE.fill(BG).shadow(epaint::Shadow { offset: [0, 10], blur: 40, spread: 0, color: Color32::from_black_alpha(120) }).corner_radius(16).inner_margin(Margin::same(24))).show(ctx, |ui| {
            ui.set_width(440.0);
            match &mut d {
                Dialog::Share(s) => keep = self.share_ui(ui, s),
                Dialog::Export(e) => keep = self.export_ui(ui, e),
                Dialog::Rename { path, name } => {
                    ui.label(strong("Yeniden adlandır", 20.0));
                    let r = ui.add(TextEdit::singleline(name).desired_width(f32::INFINITY).margin(vec2(10.0, 8.0)));
                    r.request_focus();
                    let enter = ui.input(|i| i.key_pressed(Key::Enter));
                    let (ok, no) = footer(ui, "Kaydet", ACCENT, !name.trim().is_empty());
                    if ok || (enter && !name.trim().is_empty()) {
                        let to = path.with_file_name(format!("{}.mp4", sanitize(name)));
                        if to != *path {
                            let r = if to.exists() { Err("Bu adda bir klip zaten var".to_string()) } else { std::fs::rename(&*path, &to).map_err(|e| format!("Adlandırılamadı: {e}")) };
                            match r {
                                Ok(()) => {
                                    self.meta.renamed(path, &to);
                                    for v in self.lib.only.iter_mut().chain(self.session.as_mut().map(|s| &mut s.info.clips)) {
                                        v.iter_mut().filter(|x| **x == *path).for_each(|x| *x = to.clone());
                                    }
                                    if let Some(d) = self.drafts.remove(path) {
                                        self.drafts.insert(to.clone(), d);
                                    }
                                    if let Some(e) = &mut self.editor {
                                        e.renamed(path, &to);
                                    }
                                    self.lib.refresh(&self.ctx, &self.cfg.clips_dir);
                                }
                                Err(e) => self.note(e, true),
                            }
                        }
                        keep = false;
                    }
                    keep &= !no;
                }
                Dialog::Delete(p) => {
                    ui.label(strong("Klip silinsin mi?", 20.0));
                    ui.label(dim(format!("“{}” Geri Dönüşüm Kutusu'na taşınacak.", p.file_stem().unwrap_or_default().to_string_lossy())));
                    let (ok, no) = footer(ui, "Sil", RED, true);
                    if ok {
                        match self.remove_clip(p) {
                            Ok(()) => self.note("Klip Geri Dönüşüm Kutusu'na taşındı", false),
                            Err(e) => self.note(format!("Silinemedi: {e}"), true),
                        }
                        self.lib.refresh(&self.ctx, &self.cfg.clips_dir);
                    }
                    keep = !ok && !no;
                }
                Dialog::Sources => {
                    ui.label(strong("Başka programdan klipleri aktar", 20.0));
                    ui.label(dim("Kliplerinin olduğu programı seç."));
                    ui.add_space(6.0);
                    row(ui, "SteelSeries GG", if self.steelseries { "Moments klipleri" } else { "Bu bilgisayarda bulunamadı" }, |ui| {
                        if button(ui, "", "Seç", Some(ACCENT), self.steelseries).clicked() {
                            self.find_steelseries();
                            keep = false;
                        }
                    });
                    ui.add_space(8.0);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if button(ui, "", "Vazgeç", None, true).clicked() {
                            keep = false;
                        }
                    });
                }
                Dialog::Import(f) => {
                    let Some(x) = f else { return };
                    ui.label(strong("SteelSeries GG klipleri aktarılsın mı?", 20.0));
                    ui.label(format!("{} klip bulundu ({}).", x.len(), fmt_size(x.bytes)));
                    ui.label(dim("Oyunlarına göre ayrılır; tarihleri, kırpmaları ve ses ayarları da gelir. SteelSeries'teki asılları olduğu gibi kalır."));
                    if x.already > 0 {
                        ui.label(dim(format!("{} klip zaten burada, yeniden aktarılmaz.", x.already)));
                    }
                    if !x.copy {
                        ui.label(dim("Aynı diskte oldukları için ek yer kaplamaz."));
                    } else if x.fits() {
                        ui.label(dim(format!("Klip klasörün başka diskte olduğu için kopyalanır; {} boş yerin var.", fmt_size(x.free))));
                    } else {
                        ui.colored_label(ORANGE, format!("Kopyalamak için yer yetmiyor: {} boş. Klip klasörünü SteelSeries kliplerinin olduğu diske alırsan yer gerekmez.", fmt_size(x.free)));
                    }
                    let (ok, no) = footer(ui, "Aktar", ACCENT, x.fits());
                    if ok {
                        if self.job.is_some() {
                            self.note("Önce süren işin bitmesini bekleyin", true);
                        } else if let Some(x) = f.take() {
                            let dir = PathBuf::from(&self.cfg.clips_dir);
                            self.run_job("SteelSeries klipleri aktarılıyor", move |pr| steelseries::import(x, &dir, pr));
                            keep = false;
                        }
                    }
                    keep &= !no;
                }
                Dialog::Webhook { name, url, err } => {
                    ui.label(strong("Discord kanalı ekle", 20.0));
                    ui.label(dim("Discord'da: Kanal ayarları → Entegrasyonlar → Webhook'lar → Yeni Webhook → URL'yi Kopyala"));
                    ui.add_space(6.0);
                    ui.label("Görünen ad");
                    ui.add(TextEdit::singleline(name).hint_text("ör. Klipler kanalı").desired_width(f32::INFINITY).margin(vec2(10.0, 8.0)));
                    ui.label("Webhook adresi");
                    ui.add(TextEdit::singleline(url).password(true).hint_text("https://discord.com/api/webhooks/…").desired_width(f32::INFINITY).margin(vec2(10.0, 8.0)));
                    if !err.is_empty() {
                        ui.colored_label(RED, &*err);
                    }
                    let (ok, no) = footer(ui, "Ekle", ACCENT, !url.trim().is_empty());
                    if ok {
                        match discord::parse_webhook(url).and_then(|_| discord::protect(url.trim())) {
                            Ok(secret) => {
                                let n = if name.trim().is_empty() { format!("Kanal {}", self.cfg.webhooks.len() + 1) } else { name.trim().to_string() };
                                self.cfg.webhooks.push(Webhook { name: n, secret });
                                keep = false;
                            }
                            Err(e) => *err = e,
                        }
                    }
                    keep &= !no;
                }
            }
        });
        if keep && !m.should_close() && self.dialog.is_none() {
            self.dialog = Some(d);
        } else if self.dialog.is_none() {
            self.ghost = Some((m.response.rect, std::time::Instant::now()));
            self.dialog_at = None;
        }
    }

    /// Galeriden: kaydedilmemiş düzenleme ya da kırpma varsa onunla paylaşılır.
    /// Klibi, küçük resmini ve bilgilerini kaldırır; dosya Geri Dönüşüm Kutusu'na gider.
    pub fn remove_clip(&mut self, p: &Path) -> Res<()> {
        if self.editor.as_ref().is_some_and(|e| e.path == *p) {
            self.editor = None;
        }
        // Resim adı klibin boyutundan türer; dosya gitmeden hesaplanmalı
        let thumbs = [None, super::library::middle(self.meta.kept(p))].map(|at| crate::media::image::thumb_path(p, at));
        let q = p.to_path_buf();
        // Kabuk işlemi STA ister
        std::thread::spawn(move || recycle(&q)).join().unwrap_or_else(|_| Err("silinemedi".into()))?;
        self.meta.removed(p);
        self.drafts.remove(p);
        for t in thumbs {
            let _ = std::fs::remove_file(t);
        }
        Ok(())
    }

    pub fn share_clip(&mut self, path: &Path, dur: f64) {
        let mut edit = self.drafts.get(path).cloned();
        if edit.is_none() {
            edit = probe(path).ok().and_then(|i| {
                let mut e = Edit::new(&i);
                self.meta.get(path).apply(&mut e, i.duration).then_some(e)
            });
        }
        let dur = edit.as_ref().map_or(dur, |e| e.duration());
        self.open_share(path, edit, dur);
    }

    pub fn open_share(&mut self, path: &Path, mut edit: Option<Edit>, dur: f64) {
        let mut size = std::fs::metadata(path).map_or(0, |m| m.len());
        let info = probe(path).ok();
        // Discord yalnızca ilk ses kanalını çalar; ayrı kanallar tek kanalda birleşmeli
        let join = edit.is_none() && info.as_ref().is_some_and(|i| i.separate());
        if join {
            edit = info.as_ref().map(Edit::new);
        }
        if edit.is_some() {
            let full = info.map_or(dur, |i| i.duration);
            size = (size as f64 * (dur / full.max(0.1)).min(1.0)) as u64;
        }
        self.dialog = Some(Dialog::Share(Share {
            size,
            join,
            path: path.into(),
            name: path.file_stem().unwrap_or_default().to_string_lossy().into_owned(),
            edit,
            dur,
            target: if self.cfg.webhooks.is_empty() { 0 } else { 1 },
            message: String::new(),
        }));
    }

    fn share_ui(&mut self, ui: &mut Ui, s: &mut Share) -> bool {
        ui.label(strong("Discord'da paylaş", 20.0));
        ui.add(Label::new(dim(format!("{} · {}", s.name, fmt_time(s.dur)))).truncate());
        ui.add_space(8.0);
        ui.label(strong("Nereye", 13.0));
        let mut opts: Vec<(usize, &str)> = self.cfg.webhooks.iter().enumerate().map(|(i, w)| (i + 1, w.name.as_str())).collect();
        opts.push((0, "Panoya kopyala"));
        segmented(ui, &mut s.target, &opts);
        if s.target == 0 {
            ui.label(dim("Klip hazırlanıp panoya konur; Discord'da istediğin sohbete Ctrl+V ile yapıştır."));
        } else {
            ui.add(TextEdit::multiline(&mut s.message).hint_text("Mesaj (isteğe bağlı)").desired_rows(2).desired_width(f32::INFINITY).margin(vec2(10.0, 8.0)));
        }
        if self.cfg.webhooks.is_empty() && ui.link("Tek tıkla göndermek için kanal ekle").clicked() {
            self.dialog = Some(Dialog::Webhook { name: String::new(), url: String::new(), err: String::new() });
            return false;
        }
        ui.add_space(8.0);
        ui.label(strong("Boyut sınırı", 13.0));
        segmented(ui, &mut self.cfg.discord_limit_mb, &[(0, "Orijinal"), (10, "10 MB"), (50, "50 MB"), (100, "100 MB"), (500, "500 MB")]);
        let size = fmt_size(s.size);
        if self.cfg.discord_limit_mb == 0 {
            let how = if s.join { format!("Ses, sohbet ve mikrofon birleştirilip orijinal kalitede kaydedilir (≈ {size}).") } else if s.edit.is_some() { format!("Düzenlemen orijinal kalitede kaydedilir (≈ {size}).") } else { format!("Klip hiç sıkıştırılmadan, olduğu gibi gider ({size}).") };
            ui.label(dim(how));
        } else {
            ui.label(dim(format!("Klip {size}; sınırı aşıyorsa küçültülür.")));
        }
        let (ok, no) = footer(ui, if s.target == 0 { "Hazırla ve kopyala" } else { "Paylaş" }, ACCENT, self.job.is_none());
        if !ok {
            return !no;
        }
        let hook = match s.target.checked_sub(1).and_then(|i| self.cfg.webhooks.get(i)).map(|w| discord::unprotect(&w.secret).map(|u| (w.name.clone(), u))) {
            Some(Err(_)) => {
                self.note("Webhook çözülemedi; kanalı yeniden ekleyin", true);
                return false;
            }
            Some(Ok(h)) => Some(h),
            None => None,
        };
        let (src, name, edit, msg) = (s.path.clone(), s.name.clone(), s.edit.clone(), s.message.clone());
        let to = hook.as_ref().map_or("Discord (pano)".to_string(), |h| format!("Discord: {}", h.0));
        let limit = Some(self.cfg.discord_limit_mb as u64 * 1024 * 1024).filter(|l| *l > 0);
        self.run_job("Discord için hazırlanıyor", move |pr| {
            let info = probe(&src)?;
            let size = std::fs::metadata(&src).map_err(|e| e.to_string())?.len();
            let hevc = is_hevc(&src);
            let file = if edit.is_none() && limit.is_none_or(|l| size <= l && !hevc) {
                src
            } else {
                let out = unique_path(&share_dir(), &sanitize(&name), "mp4");
                let e = edit.unwrap_or_else(|| Edit::new(&info));
                // Sınır yoksa kaynağın kendi bit hızı korunur
                let bitrate = ((size * 8) as f64 / info.duration.max(0.1)).clamp(8e6, 100e6) as u32;
                export(&src, &out, &e, &Opts { height: 0, fps: 0, bitrate, codec: Codec::H264, limit, stems: false }, pr)?;
                out
            };
            match hook {
                Some((n, url)) => {
                    pr.set(0.0);
                    discord::upload(&url, &file, &msg, pr)?;
                    Ok(format!("“{n}” kanalına gönderildi"))
                }
                None => {
                    discord::copy_file(&file)?;
                    let z = std::fs::metadata(&file).map(|m| m.len()).unwrap_or(0);
                    Ok(format!("Panoda ({}). Discord'da Ctrl+V ile yapıştır", fmt_size(z)))
                }
            }
        });
        if let Some(j) = &mut self.job {
            j.share = Some((s.path.clone(), to));
        }
        false
    }

    fn export_ui(&mut self, ui: &mut Ui, x: &mut Export) -> bool {
        ui.label(strong("Dışa aktar", 20.0));
        ui.label(dim("Orijinal klibe dokunulmaz, yeni bir dosya oluşturulur."));
        ui.add_space(6.0);
        ui.label(strong("Dosya adı", 13.0));
        ui.add(TextEdit::singleline(&mut x.name).desired_width(f32::INFINITY).margin(vec2(10.0, 8.0)));
        ui.label(strong("Çözünürlük", 13.0));
        segmented(ui, &mut x.height, &[(0, "Kaynak"), (1440, "1440p"), (1080, "1080p"), (720, "720p"), (480, "480p")]);
        ui.label(strong("Kare hızı", 13.0));
        segmented(ui, &mut x.fps, &[(0, "Kaynak"), (60, "60"), (30, "30")]);
        ui.label(strong("Biçim", 13.0));
        segmented(ui, &mut x.hevc, &[(false, "H.264 (her yerde açılır)"), (true, "HEVC (daha küçük)")]);
        ui.horizontal(|ui| {
            ui.label(strong("Kalite", 13.0));
            slider(ui, &mut x.mbps, 2.0..=60.0, 20.0, 220.0, ACCENT);
            ui.label(dim(format!("{:.0} Mbps · ≈ {}", x.mbps, fmt_size((x.mbps as f64 * 125_000.0 * x.edit.duration()) as u64))));
        });
        if x.edit.audio.len() > 1 {
            ui.horizontal(|ui| {
                toggle(ui, &mut x.stems);
                ui.label("Ses kanallarını ayrı ayrı da sakla");
            });
        }
        let (ok, no) = footer(ui, "Dışa aktar", ACCENT, self.job.is_none() && !x.name.trim().is_empty());
        if ok {
            let out = unique_path(x.path.parent().unwrap_or(Path::new(".")), &sanitize(&x.name), "mp4");
            let (src, e) = (x.path.clone(), x.edit.clone());
            let o = Opts { height: x.height, fps: x.fps, bitrate: (x.mbps * 1e6) as u32, codec: if x.hevc { Codec::Hevc } else { Codec::H264 }, limit: None, stems: x.stems };
            self.run_job("Dışa aktarılıyor", move |pr| export(&src, &out, &e, &o, pr).map(|_| format!("Kaydedildi: {}", out.file_name().unwrap_or_default().to_string_lossy())));
        }
        !ok && !no
    }
}

/// Discord HEVC'yi oynatamayabilir; bu dosyalar H.264'e çevrilir.
fn is_hevc(p: &Path) -> bool {
    use std::io::Read;
    let mut b = vec![];
    let _ = std::fs::File::open(p).map(|f| f.take(256 * 1024).read_to_end(&mut b));
    let has = |t: &[u8]| b.windows(4).any(|w| w == t);
    has(b"hvc1") || !has(b"avc1") && !has(b"avcC")
}

/// (onay, vazgeç)
fn footer(ui: &mut Ui, ok: &str, color: Color32, enabled: bool) -> (bool, bool) {
    ui.add_space(12.0);
    let (yes, no) = ui.with_layout(Layout::right_to_left(Align::Center), |ui| (button(ui, "", ok, Some(color), enabled).clicked(), button(ui, "", "Vazgeç", None, true).clicked())).inner;
    // Boşluk onaylar; yazı alanındayken ya da Tab ile başka bir düğme seçiliyken onların işini yapar
    let space = enabled && !ui.ctx().wants_keyboard_input() && space_pressed(ui.ctx());
    (yes || space && !no, no)
}

/// Boşluğa yeni basıldı mı; basılı tutmanın ürettiği tekrarlar sayılmaz.
pub fn space_pressed(ctx: &Context) -> bool {
    ctx.input(|i| i.events.iter().any(|e| matches!(e, Event::Key { key: Key::Space, pressed: true, repeat: false, modifiers, .. } if modifiers.is_none())))
}
