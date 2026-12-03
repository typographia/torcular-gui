//! A GPUI desktop shell over the reader (Zed's UI framework): one window,
//! page navigation and zoom.  Page rasterisation runs on the background
//! executor so the UI stays responsive while a page is being drawn.

use std::sync::Arc;

use gpui::{
    App, Application, Bounds, Context, Render, RenderImage, SharedString, Window, WindowBounds,
    WindowOptions, div, img, prelude::*, px, rgb, size,
};
use image::{Frame, RgbaImage};
use torcular_content::interp::Interpreter;
use torcular_content::{PageInfo, document_info};
use torcular_syntax::{Document, PdfFile};

struct Raster {
    rgba: Vec<u8>,
    width: u32,
    height: u32,
}

struct Viewer {
    title: SharedString,
    document: Document,
    pages: Vec<PageInfo>,
    page: usize,
    dpi: f32,
    image: Option<Arc<RenderImage>>,
    shown_width: f32,
    shown_height: f32,
    rendering: bool,
    pending: bool,
    error: Option<String>,
}

fn open(path: &str, page_number: Option<u32>) -> Result<Viewer, String> {
    let bytes = std::fs::read(path).map_err(|error| format!("{path}: {error}"))?;
    let file = PdfFile::from_bytes(bytes);
    let document: Document = file.document().map_err(|error| format!("{path}: {error}"))?;
    let info = document_info(&document).map_err(|error| format!("page tree: {error}"))?;
    if info.pages.is_empty() {
        return Err("document has no pages".to_string());
    }
    let index = page_number
        .and_then(|number| info.pages.iter().position(|page| page.index == number))
        .unwrap_or(0);
    Ok(Viewer {
        title: SharedString::from(path.to_string()),
        document,
        pages: info.pages,
        page: index,
        dpi: 96.0,
        image: None,
        shown_width: 1.0,
        shown_height: 1.0,
        rendering: false,
        pending: false,
        error: None,
    })
}

fn render_raster(document: &Document, page: &PageInfo, dpi: f32) -> Result<Raster, String> {
    let mut interpreter =
        Interpreter::for_page(document, page.object_id, page.index, page.page_box.clone());
    interpreter
        .run_page(document, page.object_id)
        .map_err(|error| format!("page {}: {error}", page.index))?;
    let search = torcular_content::FontSearch::default();
    let _ = interpreter.run_annotations(document, page.object_id, &search);
    let (_layout, list) = interpreter.finish_page();
    let viewport = torcular_render::Viewport::from_page_box(&page.page_box, dpi);
    let pixmap = torcular_render::render(&list, &viewport).map_err(|error| error.to_string())?;
    let (width, height) = (pixmap.width(), pixmap.height());
    let mut rgba = Vec::with_capacity((width * height * 4) as usize);
    for pixel in pixmap.data().chunks_exact(4) {
        let alpha = u32::from(pixel[3]);
        if alpha == 0 || alpha == 255 {
            rgba.extend_from_slice(pixel);
        } else {
            let scale = |channel: u8| {
                ((u32::from(channel) * 255 + alpha / 2) / alpha).min(255) as u8
            };
            rgba.extend_from_slice(&[
                scale(pixel[0]),
                scale(pixel[1]),
                scale(pixel[2]),
                pixel[3],
            ]);
        }
    }
    Ok(Raster {
        rgba,
        width,
        height,
    })
}

impl Viewer {
    fn set_raster(&mut self, raster: Raster) {
        let buffer = match RgbaImage::from_raw(raster.width, raster.height, raster.rgba) {
            Some(buffer) => buffer,
            None => {
                self.error = Some("page bitmap size mismatch".to_string());
                return;
            }
        };
        self.image = Some(Arc::new(RenderImage::new(vec![Frame::new(buffer)])));
        self.shown_width = raster.width as f32;
        self.shown_height = raster.height as f32;
        self.error = None;
    }

    fn request_render(&mut self, cx: &mut Context<Self>) {
        if self.rendering {
            self.pending = true;
            return;
        }
        let Some(page) = self.pages.get(self.page).cloned() else {
            return;
        };
        self.rendering = true;
        self.pending = false;
        self.error = None;
        let document = self.document.clone();
        let dpi = self.dpi;
        let page_index = page.index;
        let task = cx
            .background_executor()
            .spawn(async move { render_raster(&document, &page, dpi) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            this.update(cx, |this, cx| {
                this.rendering = false;
                let stale = this.pages[this.page].index != page_index
                    || (this.dpi - dpi).abs() > f32::EPSILON;
                if !stale {
                    match result {
                        Ok(raster) => this.set_raster(raster),
                        Err(error) => this.error = Some(error),
                    }
                }
                if stale || this.pending {
                    this.request_render(cx);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn step(&mut self, delta: isize, cx: &mut Context<Self>) {
        let next = (self.page as isize + delta).clamp(0, self.pages.len() as isize - 1) as usize;
        if next != self.page {
            self.page = next;
            self.request_render(cx);
            cx.notify();
        }
    }

    fn zoom(&mut self, factor: f32, cx: &mut Context<Self>) {
        self.dpi = (self.dpi * factor).clamp(36.0, 288.0);
        self.request_render(cx);
        cx.notify();
    }
}

impl Render for Viewer {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let page_number = self.pages[self.page].index;
        let status = if self.rendering {
            "rendering...".to_string()
        } else if let Some(error) = &self.error {
            format!("error: {error}")
        } else {
            String::new()
        };
        let label = format!(
            "{}   page {}/{} ({})   {:.0} dpi   {}",
            self.title,
            self.page + 1,
            self.pages.len(),
            page_number,
            self.dpi,
            status
        );
        let button = |id: &'static str, text: &'static str| {
            div()
                .id(id)
                .px_3()
                .py_1()
                .bg(rgb(0x3a3a40))
                .rounded_sm()
                .cursor_pointer()
                .child(text)
        };
        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(rgb(0x202024))
            .text_color(rgb(0xffffff))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_3()
                    .py_2()
                    .child(button("prev", "Prev").on_click(cx.listener(|this, _, _, cx| {
                        this.step(-1, cx);
                    })))
                    .child(button("next", "Next").on_click(cx.listener(|this, _, _, cx| {
                        this.step(1, cx);
                    })))
                    .child(button("zoom-out", "-").on_click(cx.listener(|this, _, _, cx| {
                        this.zoom(1.0 / 1.25, cx);
                    })))
                    .child(button("zoom-in", "+").on_click(cx.listener(|this, _, _, cx| {
                        this.zoom(1.25, cx);
                    })))
                    .child(div().flex_1().text_lg().child(label)),
            )
            .child(
                div()
                    .flex_1()
                    .id("page-scroll")
                    .overflow_scroll()
                    .p_2()
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .justify_center()
                            .children(self.image.as_ref().map(|image| {
                                img(Arc::clone(image))
                                    .flex_none()
                                    .object_fit(gpui::ObjectFit::Fill)
                                    .w(px(self.shown_width))
                                    .h(px(self.shown_height))
                            })),
                    ),
            )
    }
}

fn main() {
    let mut args = std::env::args().skip(1);
    let mut path = None;
    let mut page = None;
    let mut selftest = false;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--selftest" => selftest = true,
            "--page" => page = args.next().and_then(|value| value.parse::<u32>().ok()),
            other => path = Some(other.to_string()),
        }
    }
    let Some(path) = path else {
        eprintln!("usage: torcular-gui <pdf> [--page N] [--selftest]");
        std::process::exit(2);
    };
    let mut viewer = match open(&path, page) {
        Ok(viewer) => viewer,
        Err(error) => {
            eprintln!("torcular-gui: {error}");
            std::process::exit(1);
        }
    };
    if selftest {
        let raster = render_raster(&viewer.document, &viewer.pages[viewer.page], viewer.dpi)
            .map_err(|error| {
                eprintln!("torcular-gui: {error}");
                std::process::exit(1);
            })
            .unwrap();
        println!(
            "torcular-gui selftest: page {}/{} {}x{}",
            viewer.page + 1,
            viewer.pages.len(),
            raster.width,
            raster.height
        );
        return;
    }
    let initial_width = 900.0f32;
    let initial_height = 1000.0f32;
    let initial = render_raster(&viewer.document, &viewer.pages[viewer.page], viewer.dpi);
    match initial {
        Ok(raster) => viewer.set_raster(raster),
        Err(error) => viewer.error = Some(error),
    }
    Application::new().run(move |cx: &mut App| {
        let bounds = Bounds::centered(
            None,
            size(px(initial_width + 24.0), px(initial_height + 64.0)),
            cx,
        );
        let view = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            },
            |_, cx| {
                cx.new(|_| viewer)
            },
        )
        .expect("open window");
        let _ = view;
        cx.activate(true);
    });
}
