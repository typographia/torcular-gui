//! A GPUI desktop shell over the reader (Zed's UI framework): one window,
//! page navigation and zoom, with the page produced by the same
//! interpreter/renderer as the CLI.

use std::sync::Arc;

use gpui::{
    App, Application, Bounds, Context, Render, RenderImage, SharedString, Window, WindowBounds,
    WindowOptions, div, img, prelude::*, px, rgb, size,
};
use image::{Frame, RgbaImage};
use torcular_content::interp::Interpreter;
use torcular_content::{PageInfo, document_info};
use torcular_syntax::{Document, PdfFile};

struct Viewer {
    title: SharedString,
    document: Document,
    pages: Vec<PageInfo>,
    page: usize,
    dpi: f32,
    image: Option<Arc<RenderImage>>,
    shown_width: f32,
    shown_height: f32,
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
    let mut viewer = Viewer {
        title: SharedString::from(path.to_string()),
        document,
        pages: info.pages,
        page: index,
        dpi: 96.0,
        image: None,
        shown_width: 1.0,
        shown_height: 1.0,
    };
    viewer.render_page()?;
    Ok(viewer)
}

impl Viewer {
    fn render_page(&mut self) -> Result<(), String> {
        let page = self
            .pages
            .get(self.page)
            .ok_or_else(|| "page out of range".to_string())?;
        let mut interpreter =
            Interpreter::for_page(&self.document, page.object_id, page.index, page.page_box.clone());
        interpreter
            .run_page(&self.document, page.object_id)
            .map_err(|error| format!("page {}: {error}", page.index))?;
        let search = torcular_content::FontSearch::default();
        let _ = interpreter.run_annotations(&self.document, page.object_id, &search);
        let (_layout, list) = interpreter.finish_page();
        let viewport = torcular_render::Viewport::from_page_box(&page.page_box, self.dpi);
        let pixmap =
            torcular_render::render(&list, &viewport).map_err(|error| error.to_string())?;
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
        let buffer = RgbaImage::from_raw(width, height, rgba)
            .ok_or_else(|| "page bitmap size mismatch".to_string())?;
        self.image = Some(Arc::new(RenderImage::new(vec![Frame::new(buffer)])));
        self.shown_width = width as f32;
        self.shown_height = height as f32;
        Ok(())
    }

    fn step(&mut self, delta: isize) {
        let next = (self.page as isize + delta).clamp(0, self.pages.len() as isize - 1) as usize;
        if next != self.page {
            self.page = next;
            let _ = self.render_page();
        }
    }

    fn zoom(&mut self, factor: f32) {
        self.dpi = (self.dpi * factor).clamp(36.0, 288.0);
        let _ = self.render_page();
    }
}

impl Render for Viewer {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let page_number = self.pages[self.page].index;
        let label = format!(
            "{}   page {}/{} ({})   {:.0} dpi",
            self.title,
            self.page + 1,
            self.pages.len(),
            page_number,
            self.dpi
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
                        this.step(-1);
                        cx.notify();
                    })))
                    .child(button("next", "Next").on_click(cx.listener(|this, _, _, cx| {
                        this.step(1);
                        cx.notify();
                    })))
                    .child(button("zoom-out", "-").on_click(cx.listener(|this, _, _, cx| {
                        this.zoom(1.0 / 1.25);
                        cx.notify();
                    })))
                    .child(button("zoom-in", "+").on_click(cx.listener(|this, _, _, cx| {
                        this.zoom(1.25);
                        cx.notify();
                    })))
                    .child(div().flex_1().text_lg().child(label)),
            )
            .child(
                div()
                    .flex_1()
                    .flex()
                    .justify_center()
                    .items_start()
                    .p_2()
                    .children(self.image.as_ref().map(|image| {
                        let scale = (900.0 / self.shown_width).min(1.0);
                        img(Arc::clone(image))
                            .w(px(self.shown_width * scale))
                            .h(px(self.shown_height * scale))
                    })),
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
    let viewer = match open(&path, page) {
        Ok(viewer) => viewer,
        Err(error) => {
            eprintln!("torcular-gui: {error}");
            std::process::exit(1);
        }
    };
    if selftest {
        println!("torcular-gui selftest: page {}/{}", viewer.page + 1, viewer.pages.len());
        return;
    }
    Application::new().run(move |cx: &mut App| {
        let width = viewer.shown_width.min(900.0) + 24.0;
        let height = viewer.shown_height.min(900.0) + 64.0;
        let bounds = Bounds::centered(None, size(px(width), px(height)), cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            },
            |_, cx| cx.new(|_| viewer),
        )
        .expect("open window");
        cx.activate(true);
    });
}
