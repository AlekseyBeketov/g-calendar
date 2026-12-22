//! Own-viewport renderer captures for synthetic UI review. No macOS
//! screen-recording capability, other window, account or real data is accessed.

use eframe::egui::{self, ViewportCommand};
use image::ImageEncoder as _;
use std::{
    fs::{self, OpenOptions},
    io::{self, BufWriter, Write},
    path::{Path, PathBuf},
    sync::mpsc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum VisualSurface {
    Day,
    #[default]
    Week,
    Month,
    Tasks,
    Columns,
    TaskCreate,
    Settings,
    Support,
    EventEditor,
    EventCreate,
}

impl VisualSurface {
    pub fn from_arg(value: &str) -> Option<Self> {
        match value {
            "day" => Some(Self::Day),
            "week" => Some(Self::Week),
            "month" => Some(Self::Month),
            "tasks" => Some(Self::Tasks),
            "columns" => Some(Self::Columns),
            "task-create" => Some(Self::TaskCreate),
            "settings" => Some(Self::Settings),
            "support" => Some(Self::Support),
            "event-editor" => Some(Self::EventEditor),
            "event-create" => Some(Self::EventCreate),
            _ => None,
        }
    }

    fn file_stem(self) -> &'static str {
        match self {
            Self::Day => "day",
            Self::Week => "week",
            Self::Month => "month",
            Self::Tasks => "tasks",
            Self::Columns => "columns",
            Self::TaskCreate => "task-create",
            Self::Settings => "settings",
            Self::Support => "support",
            Self::EventEditor => "event-editor",
            Self::EventCreate => "event-create",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct VisualDemoOptions {
    pub surface: VisualSurface,
    pub narrow: bool,
    pub dark: bool,
}

impl VisualDemoOptions {
    pub fn size(self) -> [f32; 2] {
        if self.narrow {
            [900.0, 680.0]
        } else {
            [1340.0, 790.0]
        }
    }
}

pub struct VisualCapture {
    frames: u8,
    requested: bool,
    sent: mpsc::Sender<io::Result<()>>,
    result: mpsc::Receiver<io::Result<()>>,
    started: Instant,
    output: PathBuf,
}

impl VisualCapture {
    pub fn new(options: VisualDemoOptions) -> io::Result<Self> {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(io::Error::other)?
            .as_nanos();
        let directory =
            std::env::temp_dir().join(format!("g-calendar-visual-{}-{stamp}", std::process::id()));
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(&directory)?;
        let variant = match (options.narrow, options.dark) {
            (false, false) => "wide-light",
            (false, true) => "wide-dark",
            (true, false) => "narrow-light",
            (true, true) => "narrow-dark",
        };
        let output = directory.join(format!("{}-{variant}.png", options.surface.file_stem()));
        let (sent, result) = mpsc::channel();
        Ok(Self {
            frames: 0,
            requested: false,
            sent,
            result,
            started: Instant::now(),
            output,
        })
    }

    pub fn after_ui(&mut self, context: &egui::Context) {
        if let Ok(result) = self.result.try_recv() {
            match result {
                Ok(()) => eprintln!("G_CALENDAR_VISUAL_PNG={}", self.output.display()),
                Err(error) => eprintln!("G_CALENDAR_VISUAL_ERROR={error}"),
            }
            context.send_viewport_cmd(ViewportCommand::Close);
            return;
        }
        if self.started.elapsed() > Duration::from_secs(8) {
            eprintln!("G_CALENDAR_VISUAL_ERROR=renderer screenshot timeout");
            context.send_viewport_cmd(ViewportCommand::Close);
            return;
        }
        self.frames = self.frames.saturating_add(1);
        // Initial render, font atlas and scrollbars settle before capture.
        if self.frames >= 4 && !self.requested {
            self.requested = true;
            let output = self.output.clone();
            let sent = self.sent.clone();
            let repaint = context.clone();
            context.request_screenshot(move |image| {
                let _ = sent.send(write_png(&output, &image));
                repaint.request_repaint();
            });
        }
        context.request_repaint_after(Duration::from_millis(32));
    }
}

fn write_png(output: &Path, image: &egui::ColorImage) -> io::Result<()> {
    let width = u32::try_from(image.width()).map_err(io::Error::other)?;
    let height = u32::try_from(image.height()).map_err(io::Error::other)?;
    if width == 0 || height == 0 {
        return Err(io::Error::other("empty renderer image"));
    }
    let pixels: Vec<u8> = image
        .pixels
        .iter()
        .flat_map(|pixel| pixel.to_array())
        .collect();
    let mut options = OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = BufWriter::new(options.open(output)?);
    let result = image::codecs::png::PngEncoder::new(&mut file)
        .write_image(&pixels, width, height, image::ExtendedColorType::Rgba8)
        .map_err(io::Error::other)
        .and_then(|()| file.flush());
    if result.is_err() {
        let _ = fs::remove_file(output);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn png_export_writes_only_the_new_synthetic_file() {
        let opts = VisualDemoOptions {
            surface: VisualSurface::Columns,
            dark: true,
            narrow: true,
        };
        let capture = VisualCapture::new(opts).unwrap();
        assert_eq!(
            capture.output.file_name().unwrap(),
            "columns-narrow-dark.png"
        );
        let p = &capture.output;
        let sample = egui::ColorImage::filled([3, 5], egui::Color32::BLUE);
        write_png(p, &sample).unwrap();
        assert_eq!(image::image_dimensions(p).unwrap(), (3, 5));
        assert!(write_png(p, &sample).is_err());
        assert_eq!(image::image_dimensions(p).unwrap(), (3, 5));
        fs::remove_dir_all(p.parent().unwrap()).unwrap();
    }
}
