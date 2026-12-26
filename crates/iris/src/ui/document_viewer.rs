//! Independent PDF / presentation viewer.
//!
//! Documents stay outside the Video / Photo / Audio playback model. The platform
//! adapter rasterizes PDF pages to GPUI images; locally installed LibreOffice can
//! convert PowerPoint / Impress files to PDF when needed.
use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tempfile::TempDir;
use zip::ZipArchive;

use super::actions::ToggleFullscreen;
use super::kit::{
    Button, ButtonSize, ButtonVariant,
    text_field::{FormEnterCallback, TextFieldKind, TextFieldSpec, render_text_field},
};
use super::views::model_listener;
use anyhow::{Context as _, Result, bail};
use gpui::{
    AnyElement, App, Context, Entity, InteractiveElement, ObjectFit, ParentElement, ScrollEvent,
    SharedString, StatefulInteractiveElement, Styled, StyledImage, Window, div, img,
    prelude::FluentBuilder, px,
};

use crate::platform;

const DEFAULT_PAGE_INTERVAL_SECS: u64 = 5;
const PAGE_INTERVAL_CHOICES: [u64; 5] = [3, 5, 10, 15, 30];
const MAX_SOURCE_DOCUMENT_BYTES: u64 = 512 * 1024 * 1024;
const MAX_PPTX_UNCOMPRESSED_BYTES: u64 = 1024 * 1024 * 1024;
const MAX_PPTX_ENTRIES: usize = 20_000;
const CONVERSION_TIMEOUT: Duration = Duration::from_secs(90);
const MAX_CONVERTED_PDF_BYTES: u64 = 1024 * 1024 * 1024;

const DOCUMENT_PAGE_FIELD: &str = "document-page-jump";

#[derive(Default)]
pub(super) struct DocumentViewerState {
    source_path: Option<PathBuf>,
    pdf_path: Option<PathBuf>,
    temp_dir: Option<Arc<TempDir>>,
    title: String,
    page_index: usize,
    page_count: usize,
    pub(super) image: Option<Arc<gpui::RenderImage>>,
    loading: bool,
    error: Option<String>,

    controls_hidden: bool,
    interval_secs: Option<u64>,
    generation: Arc<()>,
    autoplay: Option<gpui::Task<()>>,
}

impl DocumentViewerState {
    pub(super) fn is_open(&self) -> bool {
        self.source_path.is_some()
    }

    fn reset(&mut self) {
        *self = Self::default();
    }
}

pub(super) fn is_document_path(path: &Path) -> bool {
    path.extension().is_some_and(|ext| {
        ["pdf", "pptx"]
            .iter()
            .any(|candidate| ext.eq_ignore_ascii_case(candidate))
    })
}

struct LoadedDocument {
    pdf_path: PathBuf,
    temp_dir: Option<Arc<TempDir>>,
    page_count: usize,
    image: Arc<gpui::RenderImage>,
}

fn find_office_converter() -> Option<PathBuf> {
    if let Some(explicit) = std::env::var_os("IRIS_LIBREOFFICE_PATH") {
        let path = PathBuf::from(explicit);
        if path.is_absolute() && path.is_file() {
            return Some(path);
        }
    }

    if platform::IS_WINDOWS {
        for variable in ["ProgramFiles", "ProgramFiles(x86)"] {
            if let Some(root) = std::env::var_os(variable) {
                for exe in ["soffice.com", "soffice.exe"] {
                    let path = PathBuf::from(&root)
                        .join("LibreOffice")
                        .join("program")
                        .join(exe);
                    if path.is_absolute() && path.is_file() {
                        return Some(path);
                    }
                }
            }
        }
    }

    if platform::IS_MACOS {
        let bundled = PathBuf::from("/Applications/LibreOffice.app/Contents/MacOS/soffice");
        if bundled.is_file() {
            return Some(bundled);
        }
    }

    let executable_names: &[&str] = if platform::IS_WINDOWS {
        &["soffice.com", "soffice.exe", "soffice", "libreoffice.exe"]
    } else {
        &["soffice", "libreoffice"]
    };
    std::env::var_os("PATH")
        .into_iter()
        .flat_map(|value| std::env::split_paths(&value).collect::<Vec<_>>())
        .flat_map(|folder| executable_names.iter().map(move |name| folder.join(name)))
        .find(|path| path.is_absolute() && path.is_file())
}

fn wait_for_child(child: &mut Child, generation: &std::sync::Weak<()>) -> Result<()> {
    let deadline = Instant::now() + CONVERSION_TIMEOUT;
    loop {
        if let Some(status) = child
            .try_wait()
            .context("could not check LibreOffice status")?
        {
            if status.success() {
                return Ok(());
            }
            bail!("LibreOffice could not convert the presentation");
        }
        if generation.upgrade().is_none() || Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            bail!("LibreOffice conversion timed out");
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn validate_pptx_archive(source: &Path) -> Result<()> {
    let file = File::open(source).context("could not read the PPTX package")?;
    let mut archive = ZipArchive::new(file).context("PPTX is not a valid ZIP package")?;
    if archive.index_for_name("ppt/presentation.xml").is_none()
        || archive.index_for_name("[Content_Types].xml").is_none()
    {
        bail!("PPTX package does not contain a presentation");
    }
    if archive.len() > MAX_PPTX_ENTRIES {
        bail!("PPTX package contains too many entries");
    }
    let mut expanded_bytes = 0u64;
    for index in 0..archive.len() {
        let entry = archive
            .by_index(index)
            .context("could not inspect a PPTX package entry")?;
        expanded_bytes = expanded_bytes.saturating_add(entry.size());
        if expanded_bytes > MAX_PPTX_UNCOMPRESSED_BYTES {
            bail!("PPTX uncompressed content exceeds the 1 GiB safety limit");
        }
    }
    Ok(())
}

fn prepare_pdf(
    source: &Path,
    generation: &std::sync::Weak<()>,
) -> Result<(PathBuf, Option<Arc<TempDir>>)> {
    let metadata = std::fs::metadata(source).context("document file does not exist")?;
    if !metadata.is_file() || metadata.len() == 0 || metadata.len() > MAX_SOURCE_DOCUMENT_BYTES {
        bail!("document file is empty or exceeds the 512 MiB limit");
    }
    let ext = source
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or("");
    if ext.eq_ignore_ascii_case("pdf") {
        return Ok((std::path::absolute(source)?, None));
    }

    if !ext.eq_ignore_ascii_case("pptx") {
        bail!("Only PDF and PPTX documents are supported");
    }
    validate_pptx_archive(source)?;

    let converter = find_office_converter().ok_or_else(|| {
        anyhow::anyhow!(
            "PPTX preview requires LibreOffice. Install LibreOffice or set IRIS_LIBREOFFICE_PATH to its soffice executable."
        )
    })?;
    let temp_dir = Arc::new(
        tempfile::Builder::new()
            .prefix("iris-document-")
            .tempdir()?,
    );
    let file_stem = source
        .file_stem()
        .and_then(|value| value.to_str())
        .filter(|value| !value.is_empty())
        .unwrap_or("presentation");
    let output = temp_dir.path().join(format!("{file_stem}.pdf"));
    let profile = temp_dir.path().join("lo-profile");
    let profile_url = url::Url::from_directory_path(&profile)
        .map_err(|_| anyhow::anyhow!("could not create a LibreOffice profile URL"))?;

    if generation.upgrade().is_none() {
        bail!("Presentation closed");
    }
    let mut child = match Command::new(converter)
        .arg("--headless")
        .arg(format!("-env:UserInstallation={profile_url}"))
        .arg("--convert-to")
        .arg("pdf")
        .arg("--outdir")
        .arg(temp_dir.path())
        .arg(std::path::absolute(source)?)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(child) => child,
        Err(error) => return Err(error).context("could not start LibreOffice"),
    };

    wait_for_child(&mut child, generation)?;
    let metadata = std::fs::metadata(&output).context("LibreOffice did not produce a PDF")?;
    if !metadata.is_file() || metadata.len() == 0 || metadata.len() > MAX_CONVERTED_PDF_BYTES {
        bail!("converted PDF is empty or too large");
    }
    Ok((output, Some(temp_dir)))
}

impl super::WindowShell {
    pub(super) fn window_occupancy(&self) -> iris_app::WindowOccupancy {
        use iris_app::WindowOccupancy;
        let document = &self.document_viewer;
        if !document.is_open() {
            self.app.window_occupancy()
        } else if document.loading {
            WindowOccupancy::Loading
        } else if document.pdf_path.is_none() {
            WindowOccupancy::Failed
        } else {
            WindowOccupancy::Document
        }
    }

    pub(super) fn open_document(&mut self, source: PathBuf, cx: &mut Context<Self>) {
        if !is_document_path(&source) {
            return;
        }
        self.cancel_media_loads();
        self.save_progress_sync();
        if !self.advance_plugin_media(cx) {
            return;
        }
        self.stop_slideshow();
        self.end_photo_peek(None, cx);
        self.close_plugin_browse();
        if self.app.stop_to_idle().is_err() {
            self.show_toast(
                self.ui_locale()
                    .pick("无法停止当前播放", "Could not stop playback"),
                cx,
            );
            return;
        }
        if self.settings().privacy_mode {
            platform::clear_os_recent_documents();
        }
        self.document_viewer.reset();

        let generation = Arc::downgrade(&self.document_viewer.generation);
        self.document_viewer.source_path = Some(source.clone());
        self.document_viewer.interval_secs = Some(DEFAULT_PAGE_INTERVAL_SECS);
        self.document_viewer.controls_hidden = false;
        self.set_form_value(DOCUMENT_PAGE_FIELD, "1");
        self.document_viewer.title = source
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("Document")
            .to_owned();
        self.document_viewer.loading = true;

        let conversion = generation.clone();
        let worker = cx.background_executor().spawn(async move {
            let (pdf_path, temp_dir) =
                prepare_pdf(&source, &conversion).map_err(|error| error.to_string())?;
            match platform::render_pdf_page(&pdf_path, 0) {
                Ok((page_count, image)) => Ok(LoadedDocument {
                    pdf_path,
                    temp_dir,
                    page_count,
                    image,
                }),
                Err(error) => Err(error.to_string()),
            }
        });
        cx.spawn(async move |this, cx| {
            let result = worker.await;
            let _ = this.update(cx, |this, cx| {
                if generation.upgrade().is_none() {
                    drop(result);
                    return;
                }
                this.document_viewer.loading = false;
                match result {
                    Ok(loaded) => {
                        this.document_viewer.pdf_path = Some(loaded.pdf_path);
                        this.document_viewer.temp_dir = loaded.temp_dir;
                        this.document_viewer.page_count = loaded.page_count;
                        this.document_viewer.page_index = 0;
                        this.document_viewer.image = Some(loaded.image);
                    }
                    Err(message) => {
                        this.document_viewer.autoplay = None;
                        this.document_viewer.error = Some(message);
                    }
                }
                this.notify_ui(cx);
            });
        })
        .detach();
        self.notify_ui(cx);
    }

    pub(super) fn close_document(&mut self, cx: &mut Context<Self>) {
        if self.document_viewer.is_open() {
            self.document_viewer.reset();
            self.notify_ui(cx);
        }
    }

    pub(super) fn next_document_page(&mut self, cx: &mut Context<Self>) {
        self.document_viewer.autoplay = None;
        if self.document_viewer.page_index + 1 < self.document_viewer.page_count {
            self.load_document_page(self.document_viewer.page_index + 1, cx);
        } else {
            self.notify_ui(cx);
        }
    }

    pub(super) fn previous_document_page(&mut self, cx: &mut Context<Self>) {
        self.document_viewer.autoplay = None;
        if self.document_viewer.page_index > 0 {
            self.load_document_page(self.document_viewer.page_index - 1, cx);
        }
    }

    pub(super) fn first_document_page(&mut self, cx: &mut Context<Self>) {
        self.document_viewer.autoplay = None;
        if self.document_viewer.page_count > 0 && self.document_viewer.page_index != 0 {
            self.load_document_page(0, cx);
        }
    }

    pub(super) fn last_document_page(&mut self, cx: &mut Context<Self>) {
        self.document_viewer.autoplay = None;
        if self.document_viewer.page_count > 0 {
            self.load_document_page(self.document_viewer.page_count - 1, cx);
        }
    }

    pub(super) fn jump_document_page(&mut self, value: &str, cx: &mut Context<Self>) {
        let Ok(page) = value.trim().parse::<usize>() else {
            self.document_viewer.error = Some("请输入有效页码 / Enter a valid page number".into());
            self.notify_ui(cx);
            return;
        };
        if page == 0 || page > self.document_viewer.page_count {
            self.document_viewer.error = Some(format!(
                "页码范围为 1–{} / Page number must be between 1 and {}",
                self.document_viewer.page_count, self.document_viewer.page_count
            ));
            self.notify_ui(cx);
            return;
        }
        self.document_viewer.autoplay = None;
        self.load_document_page(page - 1, cx);
    }

    pub(super) fn cycle_document_interval(&mut self, cx: &mut Context<Self>) {
        let current = self
            .document_viewer
            .interval_secs
            .unwrap_or(DEFAULT_PAGE_INTERVAL_SECS);
        let index = PAGE_INTERVAL_CHOICES
            .iter()
            .position(|value| *value == current)
            .unwrap_or(1);
        let next = PAGE_INTERVAL_CHOICES[(index + 1) % PAGE_INTERVAL_CHOICES.len()];
        self.document_viewer.interval_secs = Some(next);
        self.notify_ui(cx);
    }

    pub(super) fn toggle_document_controls(&mut self, cx: &mut Context<Self>) {
        self.document_viewer.controls_hidden = !self.document_viewer.controls_hidden;
        self.notify_ui(cx);
    }

    pub(super) fn document_page_click(&mut self, cx: &mut Context<Self>) {
        self.next_document_page(cx);
    }

    fn load_document_page(&mut self, page_index: usize, cx: &mut Context<Self>) {
        let Some(path) = self.document_viewer.pdf_path.clone() else {
            return;
        };
        if self.document_viewer.loading {
            return;
        }
        self.document_viewer.loading = true;
        self.document_viewer.error = None;
        self.document_viewer.image = None;
        self.document_viewer.page_index = page_index;
        self.set_form_value(DOCUMENT_PAGE_FIELD, (page_index + 1).to_string());
        let generation = Arc::downgrade(&self.document_viewer.generation);
        let temp_dir = self.document_viewer.temp_dir.clone();
        let worker = cx.background_executor().spawn(async move {
            let _temp_dir = temp_dir;
            platform::render_pdf_page(&path, page_index).map_err(|error| error.to_string())
        });
        cx.spawn(async move |this, cx| {
            let result = worker.await;
            let _ = this.update(cx, |this, cx| {
                if generation.upgrade().is_none() {
                    return;
                }
                this.document_viewer.loading = false;
                match result {
                    Ok((page_count, image)) => {
                        this.document_viewer.page_count = page_count;
                        this.document_viewer.image = Some(image);
                    }
                    Err(message) => {
                        this.document_viewer.autoplay = None;
                        this.document_viewer.error = Some(message);
                    }
                }
                this.notify_ui(cx);
            });
        })
        .detach();
        self.notify_ui(cx);
    }

    pub(super) fn toggle_document_playback(&mut self, cx: &mut Context<Self>) {
        if !self.document_viewer.is_open()
            || self.document_viewer.page_count == 0
            || self.document_viewer.loading
        {
            return;
        }
        if self.document_viewer.autoplay.is_some() {
            self.document_viewer.autoplay = None;
            self.notify_ui(cx);
            return;
        }
        if self.document_viewer.page_index + 1 >= self.document_viewer.page_count {
            self.document_viewer.page_index = 0;
            self.load_document_page(0, cx);
        }

        let generation = Arc::downgrade(&self.document_viewer.generation);
        self.document_viewer.autoplay = Some(cx.spawn(async move |this, cx| {
            loop {
                let interval = this
                    .update(cx, |this, _| {
                        this.document_viewer
                            .interval_secs
                            .unwrap_or(DEFAULT_PAGE_INTERVAL_SECS)
                    })
                    .unwrap_or(DEFAULT_PAGE_INTERVAL_SECS);
                cx.background_executor()
                    .timer(Duration::from_secs(interval))
                    .await;
                let keep_playing = this
                    .update(cx, |this, cx| {
                        if generation.upgrade().is_none() || this.document_viewer.autoplay.is_none()
                        {
                            return false;
                        }
                        if this.document_viewer.loading {
                            return true;
                        }
                        if this.document_viewer.page_index + 1 >= this.document_viewer.page_count {
                            this.document_viewer.autoplay = None;
                            this.notify_ui(cx);
                            return false;
                        }
                        let next_page = this.document_viewer.page_index + 1;
                        this.load_document_page(next_page, cx);
                        true
                    })
                    .unwrap_or(false);
                if !keep_playing {
                    break;
                }
            }
        }));
        self.notify_ui(cx);
    }
}

fn document_button(
    model: &Entity<super::WindowShell>,
    id: &'static str,
    label: impl Into<SharedString>,
    variant: ButtonVariant,
    disabled: bool,
    theme: crate::theme::ThemeTokens,
    action: impl Fn(&mut super::WindowShell, &mut Window, &mut Context<super::WindowShell>) + 'static,
) -> AnyElement {
    Button::text(id, label, variant, ButtonSize::Sm, theme)
        .disabled(disabled)
        .on_click(model_listener(model, move |this, _, window, cx| {
            action(this, window, cx);
        }))
}

pub(super) fn render_overlay(
    model: &Entity<super::WindowShell>,
    document: &DocumentViewerState,
    theme: crate::theme::ThemeTokens,
    locale: iris_core::locale::UiLocale,
    window: &Window,
    cx: &App,
) -> impl gpui::IntoElement {
    let title = document.title.clone();
    let page_label = if document.page_count > 0 {
        format!("{} / {}", document.page_index + 1, document.page_count)
    } else {
        "— / —".to_owned()
    };
    let image = document.image.clone();
    let loading = document.loading;
    let playing = document.autoplay.is_some();
    let error = document.error.clone();
    let controls_hidden = document.controls_hidden;
    let interval_secs = document.interval_secs.unwrap_or(DEFAULT_PAGE_INTERVAL_SECS);
    let has_pages = document.page_count > 0;

    let page_jump_callback: FormEnterCallback = std::rc::Rc::new(|this, _, cx| {
        let value = this.form_value(DOCUMENT_PAGE_FIELD).to_owned();
        this.jump_document_page(&value, cx);
    });
    let page_jump_input = render_text_field(
        model,
        TextFieldSpec {
            id: "document-page-jump".into(),
            kind: TextFieldKind::Form {
                key: DOCUMENT_PAGE_FIELD.into(),
                seed: Some((document.page_index + 1).to_string()),
                secret: false,
                on_enter: Some(page_jump_callback),
            },
            placeholder: locale.pick("页码", "Page").into(),
            height: theme.control_h_sm,
            leading_icon: None,
            borderless: false,
        },
        Some(window),
        cx,
    );

    let close_button = document_button(
        model,
        "document-close",
        locale.pick("关闭", "Close"),
        ButtonVariant::Secondary,
        false,
        theme,
        |this, _, cx| this.close_document(cx),
    );
    let hide_button = document_button(
        model,
        "document-hide-controls",
        locale.pick("隐藏控制栏", "Hide controls"),
        ButtonVariant::Secondary,
        false,
        theme,
        |this, _, cx| this.toggle_document_controls(cx),
    );
    let fullscreen_button = document_button(
        model,
        "document-fullscreen",
        if window.is_fullscreen() {
            locale.pick("退出全屏", "Exit fullscreen")
        } else {
            locale.pick("全屏", "Fullscreen")
        },
        ButtonVariant::Secondary,
        false,
        theme,
        |this, window, cx| {
            let entering_fullscreen = !window.is_fullscreen();
            this.toggle_fullscreen(&ToggleFullscreen, window, cx);
            this.document_viewer.controls_hidden = entering_fullscreen;
            this.notify_ui(cx);
        },
    );
    let first_button = document_button(
        model,
        "document-first",
        locale.pick("首页", "First"),
        ButtonVariant::Secondary,
        !has_pages || document.page_index == 0,
        theme,
        |this, _, cx| this.first_document_page(cx),
    );
    let previous_button = document_button(
        model,
        "document-previous",
        locale.pick("上一页", "Previous"),
        ButtonVariant::Secondary,
        !has_pages || document.page_index == 0 || loading,
        theme,
        |this, _, cx| this.previous_document_page(cx),
    );
    let play_button = document_button(
        model,
        "document-play",
        if playing {
            locale.pick("暂停", "Pause")
        } else {
            locale.pick("播放", "Play")
        },
        ButtonVariant::Primary,
        !has_pages || loading,
        theme,
        |this, _, cx| this.toggle_document_playback(cx),
    );
    let next_button = document_button(
        model,
        "document-next",
        locale.pick("下一页", "Next"),
        ButtonVariant::Secondary,
        !has_pages || document.page_index + 1 >= document.page_count || loading,
        theme,
        |this, _, cx| this.next_document_page(cx),
    );
    let last_button = document_button(
        model,
        "document-last",
        locale.pick("末页", "Last"),
        ButtonVariant::Secondary,
        !has_pages || document.page_index + 1 >= document.page_count,
        theme,
        |this, _, cx| this.last_document_page(cx),
    );
    let interval_button = document_button(
        model,
        "document-interval",
        format!("{interval_secs}s"),
        ButtonVariant::Chip,
        false,
        theme,
        |this, _, cx| this.cycle_document_interval(cx),
    );
    let jump_button = document_button(
        model,
        "document-jump",
        locale.pick("跳转", "Go"),
        ButtonVariant::Secondary,
        !has_pages,
        theme,
        |this, _, cx| {
            let value = this.form_value(DOCUMENT_PAGE_FIELD).to_owned();
            this.jump_document_page(&value, cx);
        },
    );
    let show_controls_button = document_button(
        model,
        "document-show-controls",
        locale.pick("显示控制栏", "Show controls"),
        ButtonVariant::Secondary,
        false,
        theme,
        |this, _, cx| this.toggle_document_controls(cx),
    );

    div()
        .id("document-viewer-overlay")
        .occlude()
        .overflow_hidden()
        .absolute()
        .inset_0()
        .flex()
        .flex_col()
        .bg(theme.window_bg)
        .when(!controls_hidden, |d| {
            d.child(
                div()
                    .flex_wrap()
                    .py(px(8.))
                    .px(px(18.))
                    .flex()
                    .items_center()
                    .justify_between()
                    .border_b_1()
                    .border_color(theme.line)
                    .child(
                        div()
                            .min_w(px(0.))
                            .flex_1()
                            .text_size(theme.text_md)
                            .text_color(theme.text)
                            .truncate()
                            .child(title),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .child(hide_button)
                            .child(fullscreen_button)
                            .child(close_button),
                    ),
            )
        })
        .child(
            div()
                .id("document-page")
                .flex_1()
                .min_h(px(0.))
                .flex()
                .items_center()
                .justify_center()
                .px(px(16.))
                .py(px(10.))
                .on_click(model_listener(model, |this, _, _, cx| {
                    cx.stop_propagation();
                    this.document_page_click(cx);
                }))
                .on_scroll(model_listener(model, |this, ev: &ScrollEvent, _, cx| {
                    let delta = ev.delta.pixel_delta(px(20.)).y;
                    if delta < px(0.) {
                        this.next_document_page(cx);
                    } else if delta > px(0.) {
                        this.previous_document_page(cx);
                    }
                    cx.stop_propagation();
                }))
                .when_some(image, |d, image| {
                    d.child(img(image).size_full().object_fit(ObjectFit::Contain))
                })
                .when(loading, |d| {
                    d.child(
                        div()
                            .text_color(theme.text_dim)
                            .text_size(theme.text_md)
                            .child(locale.pick("正在加载页面…", "Loading page…")),
                    )
                })
                .when_some(error, |d, error| {
                    d.child(
                        div()
                            .max_w(px(720.))
                            .px(px(18.))
                            .py(px(14.))
                            .rounded(theme.radius_lg)
                            .bg(theme.overlay)
                            .text_color(theme.text)
                            .child(error),
                    )
                }),
        )
        .when(!controls_hidden, |d| {
            d.child(
                div()
                    .flex_wrap()
                    .py(px(8.))
                    .px(px(12.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .gap(px(8.))
                    .border_t_1()
                    .border_color(theme.line)
                    .child(first_button)
                    .child(previous_button)
                    .child(play_button)
                    .child(next_button)
                    .child(last_button)
                    .child(interval_button)
                    .child(div().w(px(112.)).child(page_jump_input))
                    .child(jump_button)
                    .child(
                        div()
                            .min_w(px(74.))
                            .text_size(theme.text_sm)
                            .text_color(theme.text_dim)
                            .child(page_label),
                    ),
            )
        })
        .when(controls_hidden, |d| {
            d.child(
                div()
                    .absolute()
                    .top(px(16.))
                    .right(px(16.))
                    .child(show_controls_button),
            )
        })
}

#[cfg(test)]
mod tests {
    use super::is_document_path;
    use std::path::Path;

    #[test]
    fn a_closed_document_invalidates_work_and_releases_its_page() {
        let mut state = super::DocumentViewerState {
            source_path: Some("a.pdf".into()),
            page_count: 5,
            page_index: 3,
            ..Default::default()
        };
        let worker = std::sync::Arc::downgrade(&state.generation);
        state.reset();
        assert!(worker.upgrade().is_none());
        assert!(!state.is_open());
        assert_eq!(state.page_index, 0);
    }

    #[test]
    fn reject_non_presentation_zip_before_invoking_a_converter() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("empty.pptx");
        zip::ZipWriter::new(std::fs::File::create(&file).unwrap())
            .finish()
            .unwrap();
        assert!(super::validate_pptx_archive(&file).is_err());
    }

    #[test]
    fn page_interval_options_are_bounded() {
        assert_eq!(super::PAGE_INTERVAL_CHOICES, [3, 5, 10, 15, 30]);
        assert_eq!(super::DEFAULT_PAGE_INTERVAL_SECS, 5);
    }

    #[test]
    fn document_extensions_are_case_insensitive_and_exclude_media() {
        for path in ["lesson.pdf", "deck.Pptx"] {
            assert!(is_document_path(Path::new(path)), "{path}");
        }
        for path in [
            "movie.mp4",
            "photo.jpg",
            "song.mp3",
            "notes.txt",
            "legacy.ppt",
            "slides.odp",
        ] {
            assert!(!is_document_path(Path::new(path)), "{path}");
        }
    }
}
