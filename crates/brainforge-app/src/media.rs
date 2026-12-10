//! Viewers for attachments opened in a tab: images, PDFs, audio and video.
//!
//! Video has no pure-Rust decoder (every egui player needs the system ffmpeg), so
//! videos open in the system's default player instead.

use std::fmt;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver};
use std::time::Duration;

use egui::{ColorImage, Context, Image, ScrollArea, TextureHandle, TextureOptions, Ui, vec2};
use rayon::iter::{IntoParallelIterator, ParallelIterator};
use rodio::{Decoder, DeviceSinkBuilder, MixerDeviceSink, Player, Source};

/// PDF pages are rasterized at this many pixels per point (sharp on HiDPI screens).
const PDF_SCALE: f32 = 2.0;

/// What kind of viewer a file needs, from its extension.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileKind {
    /// A Markdown note.
    Note,
    /// An image egui can decode.
    Image,
    /// A PDF document.
    Pdf,
    /// An audio file rodio can decode.
    Audio,
    /// A video file.
    Video,
    /// Anything else.
    Other,
}

impl FileKind {
    /// Classify a file name by extension.
    pub fn of(file_name: &str) -> Self {
        let extension = file_name
            .rsplit_once('.')
            .map(|(_, extension)| extension.to_ascii_lowercase());
        match extension.as_deref() {
            Some("md") => Self::Note,
            Some("png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "svg") => Self::Image,
            Some("pdf") => Self::Pdf,
            Some("mp3" | "wav" | "m4a" | "ogg" | "flac" | "3gp") => Self::Audio,
            Some("mp4" | "webm" | "ogv" | "mov" | "mkv") => Self::Video,
            _ => Self::Other,
        }
    }
}

/// A `file://` URI for a path egui's file loader can read.
pub fn file_uri(path: &Path) -> String {
    format!("file://{}", path.display())
}

/// Messages from the PDF render thread.
enum PdfMessage {
    PageCount(usize),
    Page(usize, ColorImage),
    Failed(String),
}

/// A PDF whose pages render in the background.
pub struct PdfView {
    receiver: Receiver<PdfMessage>,
    pages: Vec<Option<TextureHandle>>,
    error: Option<String>,
}

impl fmt::Debug for PdfView {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("PdfView")
            .field("pages", &self.pages.len())
            .field("error", &self.error)
            .finish_non_exhaustive()
    }
}

impl PdfView {
    /// Start rendering a PDF on background threads (pages in parallel).
    ///
    /// # Arguments
    ///
    /// * `ctx` - Repainted as pages arrive
    /// * `bytes` - The PDF file
    pub fn new(ctx: &Context, bytes: Vec<u8>) -> Self {
        let (sender, receiver) = mpsc::channel();
        let ctx = ctx.clone();
        std::thread::spawn(move || render_pdf(&ctx, Arc::new(bytes), &sender));
        Self {
            receiver,
            pages: Vec::new(),
            error: None,
        }
    }

    /// Pages rendered so far, out of the total.
    pub fn progress(&self) -> (usize, usize) {
        (self.pages.iter().flatten().count(), self.pages.len())
    }

    fn receive(&mut self, ctx: &Context) {
        for message in self.receiver.try_iter() {
            match message {
                PdfMessage::PageCount(count) => self.pages = vec![None; count],
                PdfMessage::Page(index, image) => {
                    if let Some(slot) = self.pages.get_mut(index) {
                        *slot = Some(ctx.load_texture(
                            format!("pdf-page-{index}"),
                            image,
                            TextureOptions::LINEAR,
                        ));
                    }
                }
                PdfMessage::Failed(error) => self.error = Some(error),
            }
        }
    }
}

/// Rasterize every page, in parallel, sending each as it finishes.
fn render_pdf(ctx: &Context, bytes: Arc<Vec<u8>>, sender: &mpsc::Sender<PdfMessage>) {
    use hayro::hayro_interpret::InterpreterSettings;
    use hayro::hayro_syntax::Pdf;
    use hayro::vello_cpu::color::palette::css::WHITE;
    use hayro::{PixmapSettings, RenderCache, RenderSettings};

    let count = match Pdf::new(Arc::clone(&bytes)) {
        Ok(pdf) => pdf.pages().len(),
        Err(error) => {
            let _ = sender.send(PdfMessage::Failed(format!(
                "Cannot read this PDF: {error:?}"
            )));
            ctx.request_repaint();
            return;
        }
    };
    let _ = sender.send(PdfMessage::PageCount(count));
    ctx.request_repaint();
    // Each worker parses its own copy of the document structure: hayro's caches are
    // single-threaded, and parsing is cheap next to rasterizing.
    (0..count).into_par_iter().for_each_init(
        || Pdf::new(Arc::clone(&bytes)).ok(),
        |pdf, index| {
            let Some(pdf) = pdf.as_ref() else {
                return;
            };
            let page = &pdf.pages()[index];
            let pixmap = hayro::render(
                page,
                &RenderCache::new(),
                &InterpreterSettings::default(),
                &RenderSettings::default(),
                &PixmapSettings {
                    x_scale: PDF_SCALE,
                    y_scale: PDF_SCALE,
                    bg_color: WHITE,
                },
            );
            let size = [usize::from(pixmap.width()), usize::from(pixmap.height())];
            let image = ColorImage::from_rgba_premultiplied(size, pixmap.data_as_u8_slice());
            let _ = sender.send(PdfMessage::Page(index, image));
            ctx.request_repaint();
        },
    );
}

/// Shared audio output device, opened on first use.
#[derive(Default)]
pub struct AudioOutput {
    sink: Option<MixerDeviceSink>,
}

impl fmt::Debug for AudioOutput {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AudioOutput")
            .field("open", &self.sink.is_some())
            .finish()
    }
}

impl AudioOutput {
    fn player(&mut self) -> Result<Player, String> {
        if self.sink.is_none() {
            self.sink = Some(
                DeviceSinkBuilder::open_default_sink()
                    .map_err(|error| format!("No audio output: {error}"))?,
            );
        }
        let sink = self.sink.as_ref().ok_or("No audio output")?;
        Ok(Player::connect_new(sink.mixer()))
    }
}

/// An audio file with play/pause and a seek bar.
pub struct AudioView {
    path: PathBuf,
    player: Option<Player>,
    duration: Option<Duration>,
    error: Option<String>,
}

impl fmt::Debug for AudioView {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AudioView")
            .field("path", &self.path)
            .field("loaded", &self.player.is_some())
            .field("error", &self.error)
            .finish()
    }
}

impl AudioView {
    /// An audio viewer for a file (nothing plays until Play is pressed).
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            player: None,
            duration: None,
            error: None,
        }
    }

    fn load(&mut self, output: &mut AudioOutput) {
        let result = (|| {
            let file = File::open(&self.path).map_err(|error| format!("Cannot open: {error}"))?;
            let decoder =
                Decoder::try_from(file).map_err(|error| format!("Cannot decode: {error}"))?;
            self.duration = decoder.total_duration();
            let player = output.player()?;
            player.append(decoder);
            player.pause();
            Ok::<Player, String>(player)
        })();
        match result {
            Ok(player) => self.player = Some(player),
            Err(error) => self.error = Some(error),
        }
    }

    fn show(&mut self, ui: &mut Ui, output: &mut AudioOutput) {
        let playing = self
            .player
            .as_ref()
            .is_some_and(|player| !player.is_paused() && !player.empty());
        ui.horizontal(|ui| {
            if ui.button(if playing { "Pause" } else { "Play" }).clicked() {
                if self.player.as_ref().is_none_or(Player::empty) {
                    self.player = None;
                    self.load(output);
                }
                if let Some(player) = &self.player {
                    if playing {
                        player.pause()
                    } else {
                        player.play()
                    }
                }
            }
            if ui.button("Stop").clicked()
                && let Some(player) = self.player.take()
            {
                player.stop();
            }
            let position = self.player.as_ref().map_or(Duration::ZERO, Player::get_pos);
            ui.label(format!(
                "{} / {}",
                clock(position),
                self.duration.map_or_else(|| "--:--".to_owned(), clock)
            ));
            if let (Some(player), Some(duration)) = (&self.player, self.duration) {
                let mut seconds = position.as_secs_f32();
                let slider = ui.add(
                    egui::Slider::new(&mut seconds, 0.0..=duration.as_secs_f32()).show_value(false),
                );
                if slider.changed() {
                    let _ = player.try_seek(Duration::from_secs_f32(seconds));
                }
            }
        });
        if playing {
            ui.ctx().request_repaint_after(Duration::from_millis(250));
        }
        if let Some(error) = &self.error {
            ui.colored_label(ui.visuals().error_fg_color, error);
        }
    }
}

/// `m:ss` for a duration.
fn clock(duration: Duration) -> String {
    let seconds = duration.as_secs();
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

/// A non-note file open in a tab.
pub enum FileView {
    /// An image.
    Image(PathBuf),
    /// A PDF.
    Pdf(PdfView),
    /// Audio.
    Audio(AudioView),
    /// Video or another type, opened externally.
    External(PathBuf, FileKind),
}

impl fmt::Debug for FileView {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Image(path) => formatter.debug_tuple("Image").field(path).finish(),
            Self::Pdf(view) => view.fmt(formatter),
            Self::Audio(view) => view.fmt(formatter),
            Self::External(path, kind) => formatter
                .debug_tuple("External")
                .field(path)
                .field(kind)
                .finish(),
        }
    }
}

impl FileView {
    /// The right viewer for a file.
    ///
    /// # Arguments
    ///
    /// * `ctx` - For background rendering
    /// * `path` - File on disk
    ///
    /// # Errors
    ///
    /// Returns an error if a PDF cannot be read.
    pub fn open(ctx: &Context, path: &Path) -> std::io::Result<Self> {
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy())
            .unwrap_or_default();
        Ok(match FileKind::of(&name) {
            FileKind::Image => Self::Image(path.to_path_buf()),
            FileKind::Pdf => Self::Pdf(PdfView::new(ctx, std::fs::read(path)?)),
            FileKind::Audio => Self::Audio(AudioView::new(path.to_path_buf())),
            kind => Self::External(path.to_path_buf(), kind),
        })
    }

    /// Draw the viewer.
    ///
    /// # Arguments
    ///
    /// * `ui` - Where to draw
    /// * `audio` - Shared audio device
    /// * `open_external` - Opens a file in the system's default app
    pub fn show(&mut self, ui: &mut Ui, audio: &mut AudioOutput, open_external: &dyn Fn(&Path)) {
        match self {
            Self::Image(path) => {
                ScrollArea::both().auto_shrink(false).show(ui, |ui| {
                    ui.add(
                        Image::new(file_uri(path))
                            .max_width(ui.available_width())
                            .shrink_to_fit(),
                    );
                });
            }
            Self::Pdf(view) => {
                view.receive(ui.ctx());
                if let Some(error) = &view.error {
                    ui.colored_label(ui.visuals().error_fg_color, error);
                }
                let (rendered, total) = view.progress();
                if rendered < total {
                    ui.weak(format!("Rendered {rendered} of {total} pages"));
                }
                ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
                    let width = ui.available_width();
                    for (index, page) in view.pages.iter().enumerate() {
                        match page {
                            Some(texture) => {
                                let size = texture.resolution_vec2() / PDF_SCALE;
                                let scale = (width / size.x).min(1.0);
                                ui.add(Image::new((texture.id(), size * scale)));
                            }
                            None => {
                                ui.add_sized(
                                    vec2(width, 120.0),
                                    egui::Label::new(format!("Rendering page {}...", index + 1)),
                                );
                            }
                        }
                        ui.add_space(8.0);
                    }
                });
            }
            Self::Audio(view) => {
                let name = view
                    .path
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default();
                ui.heading(name);
                view.show(ui, audio);
            }
            Self::External(path, kind) => {
                let message = if *kind == FileKind::Video {
                    "Videos play in your system's video player."
                } else {
                    "BrainForge has no viewer for this file type."
                };
                ui.label(message);
                if ui.button("Open in default app").clicked() {
                    open_external(path);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use egui_kittest::Harness;
    use egui_kittest::kittest::Queryable;

    use super::*;

    /// A one-page PDF with a filled rectangle.
    fn tiny_pdf() -> Vec<u8> {
        let content = "0 0 1 rg 10 10 50 50 re f";
        let objects = [
            "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_owned(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 80] /Contents 4 0 R >>".to_owned(),
            format!(
                "<< /Length {} >>\nstream\n{content}\nendstream",
                content.len()
            ),
        ];
        let mut pdf = b"%PDF-1.4\n".to_vec();
        let mut offsets = Vec::new();
        for (index, object) in objects.iter().enumerate() {
            offsets.push(pdf.len());
            pdf.extend(format!("{} 0 obj\n{object}\nendobj\n", index + 1).bytes());
        }
        let xref = pdf.len();
        pdf.extend(format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).bytes());
        for offset in offsets {
            pdf.extend(format!("{offset:010} 00000 n \n").bytes());
        }
        pdf.extend(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
                objects.len() + 1
            )
            .bytes(),
        );
        pdf
    }

    #[test]
    fn file_kinds_by_extension() {
        assert_eq!(FileKind::of("a.MD"), FileKind::Note);
        assert_eq!(FileKind::of("a.jpeg"), FileKind::Image);
        assert_eq!(FileKind::of("a.pdf"), FileKind::Pdf);
        assert_eq!(FileKind::of("a.flac"), FileKind::Audio);
        assert_eq!(FileKind::of("a.webm"), FileKind::Video);
        assert_eq!(FileKind::of("Makefile"), FileKind::Other);
    }

    #[test]
    fn pdf_pages_render_in_the_background() {
        let ctx = Context::default();
        let mut view = PdfView::new(&ctx, tiny_pdf());

        for _ in 0..500 {
            view.receive(&ctx);
            if view.progress() == (1, 1) || view.error.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }

        assert_eq!(view.error, None);
        assert_eq!(view.progress(), (1, 1));
        let texture = view.pages[0].as_ref().unwrap();
        assert_eq!(texture.resolution(), [200, 160]);
    }

    #[test]
    fn broken_pdf_reports_an_error() {
        let ctx = Context::default();
        let mut view = PdfView::new(&ctx, b"not a pdf".to_vec());

        for _ in 0..500 {
            view.receive(&ctx);
            if view.error.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }

        assert!(view.error.is_some());
    }

    #[test]
    fn video_opens_externally() {
        let opened = RefCell::new(Vec::new());
        let mut view = FileView::External(PathBuf::from("clip.mp4"), FileKind::Video);
        let mut audio = AudioOutput::default();
        {
            let mut harness = Harness::new_ui(|ui| {
                view.show(ui, &mut audio, &|path| {
                    opened.borrow_mut().push(path.to_path_buf())
                });
            });
            harness.run();
            harness.get_by_label("Open in default app").click();
            harness.run();
        }

        assert_eq!(opened.into_inner(), [PathBuf::from("clip.mp4")]);
    }

    #[test]
    fn audio_view_shows_controls() {
        let mut view = FileView::Audio(AudioView::new(PathBuf::from("song.mp3")));
        let mut audio = AudioOutput::default();
        let mut harness = Harness::new_ui(|ui| view.show(ui, &mut audio, &|_| {}));

        harness.run();

        harness.get_by_label("Play");
        harness.get_by_label("Stop");
        harness.get_by_label("0:00 / --:--");
    }

    #[test]
    fn clock_formats_minutes_and_seconds() {
        assert_eq!(clock(Duration::from_secs(125)), "2:05");
    }
}
