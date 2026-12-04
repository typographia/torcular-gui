//! A GPUI desktop shell over the reader (Zed's UI framework): page
//! navigation, zoom, text selection with copy, and ink annotation editing
//! saved through torcular-write.  Rasterisation runs on the background
//! executor so the UI stays responsive.

use std::sync::Arc;

use gpui::{
    App, Application, Bounds, ClipboardItem, Context, Div, FocusHandle, KeyDownEvent,
    PathPromptOptions, ScrollHandle,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ObjectFit, Render, RenderImage,
    SharedString, Window, WindowBounds, WindowOptions, canvas, div, img, point, prelude::*, px,
    quad, rgb, size,
};
use image::{Frame, RgbaImage};
use torcular_content::interp::Interpreter;
use torcular_content::{LinkTarget, OutlineItem, PageInfo, document_info, document_outlines};
use torcular_syntax::{Document, PdfFile};

mod x11_focus;

#[derive(Clone)]
struct PageLine {
    bbox: [f32; 4],
    text: String,
}

#[derive(Clone)]
struct CachedPage {
    page: u32,
    dpi: f32,
    image: Arc<RenderImage>,
    shown_width: f32,
    shown_height: f32,
    lines: Vec<PageLine>,
    widgets: Vec<FormWidget>,
    links: Vec<LinkBox>,
    transform: tiny_skia::Transform,
}

#[derive(Clone)]
struct LinkBox {
    rect: [f32; 4],
    target: LinkTarget,
}

#[derive(Clone)]
struct InkStroke {
    page: u32,
    points: Vec<(f32, f32)>,
}

const PAGE_GAP: f32 = 12.0;

#[derive(Clone)]
struct OutlineRow {
    title: String,
    page: Option<u32>,
    depth: usize,
}

#[derive(Clone)]
struct CaretMark {
    page: u32,
    rect: [f32; 4],
}

#[derive(Clone)]
struct StampMark {
    page: u32,
    rect: [f32; 4],
    text: String,
}

#[derive(Clone)]
struct HighlightMark {
    page: u32,
    rects: Vec<[f32; 4]>,
}

enum UndoStep {
    Stroke,
    Highlight,
    Caret,
    Stamp,
    Field {
        name: String,
        previous: Option<String>,
    },
}

#[derive(Clone)]
struct FormWidget {
    name: String,
    rect: [f32; 4],
    read_only: bool,
    value: String,
}

struct Raster {
    rgba: Vec<u8>,
    width: u32,
    height: u32,
    lines: Vec<PageLine>,
    widgets: Vec<FormWidget>,
    links: Vec<LinkBox>,
    transform: tiny_skia::Transform,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Select,
    Ink,
    Caret,
    Stamp,
}

#[derive(Clone)]
struct Selection {
    anchor: (f32, f32),
    cursor: (f32, f32),
    text: String,
    rects: Vec<[f32; 4]>,
}

impl Selection {
    fn new(anchor: (f32, f32)) -> Self {
        Self {
            anchor,
            cursor: anchor,
            text: String::new(),
            rects: Vec::new(),
        }
    }

    fn rect(&self) -> [f32; 4] {
        [
            self.anchor.0.min(self.cursor.0),
            self.anchor.1.min(self.cursor.1),
            self.anchor.0.max(self.cursor.0),
            self.anchor.1.max(self.cursor.1),
        ]
    }
}

struct Viewer {
    title: SharedString,
    path: String,
    document: Document,
    pages: Vec<PageInfo>,
    page: usize,
    dpi: f32,
    image: Option<Arc<RenderImage>>,
    shown_width: f32,
    shown_height: f32,
    lines: Vec<PageLine>,
    widgets: Vec<FormWidget>,
    links: Vec<LinkBox>,
    cache: Vec<CachedPage>,
    form_values: Vec<(String, String)>,
    editing: Option<usize>,
    edit_buffer: String,
    find_open: bool,
    find_query: String,
    find_matches: Vec<[f32; 4]>,
    find_index: usize,
    find_forward: bool,
    outline: Vec<OutlineRow>,
    sidebar_open: bool,
    thumbs_open: bool,
    thumbs: Vec<(u32, Arc<RenderImage>)>,
    continuous: bool,
    scroll: ScrollHandle,
    page_images: Vec<(u32, f32, Arc<RenderImage>)>,
    page_rendering: Vec<u32>,
    page_metrics: Vec<(f32, f32)>,
    page_tops: Vec<f32>,
    last_scroll_y: f32,
    scroll_ticker: bool,
    last_range: (usize, usize),
    transform: Option<tiny_skia::Transform>,
    rendering: bool,
    pending: bool,
    error: Option<String>,
    mode: Mode,
    selection: Option<Selection>,
    strokes: Vec<InkStroke>,
    highlights: Vec<HighlightMark>,
    carets: Vec<CaretMark>,
    stamps: Vec<StampMark>,
    undo: Vec<UndoStep>,
    draft: Option<Vec<(f32, f32)>>,
    status: Option<String>,
    last_click: Option<(f32, f32)>,
    focus_handle: Option<FocusHandle>,
}

fn open(path: &str, page_number: Option<u32>) -> Result<Viewer, String> {
    let bytes = std::fs::read(path).map_err(|error| format!("{path}: {error}"))?;
    let file = PdfFile::from_bytes(bytes);
    let document: Document = file
        .document()
        .map_err(|error| format!("{path}: {error}"))?;
    let info = document_info(&document).map_err(|error| format!("page tree: {error}"))?;
    if info.pages.is_empty() {
        return Err("document has no pages".to_string());
    }
    let index = page_number
        .and_then(|number| info.pages.iter().position(|page| page.index == number))
        .unwrap_or(0);
    let mut outline = Vec::new();
    collect_outline(
        &document_outlines(&document).unwrap_or_default(),
        0,
        &mut outline,
    );
    Ok(Viewer {
        title: SharedString::from(path.to_string()),
        path: path.to_string(),
        document,
        pages: info.pages,
        page: index,
        dpi: 96.0,
        image: None,
        shown_width: 1.0,
        shown_height: 1.0,
        lines: Vec::new(),
        widgets: Vec::new(),
        links: Vec::new(),
        cache: Vec::new(),
        form_values: Vec::new(),
        editing: None,
        edit_buffer: String::new(),
        find_open: false,
        find_query: String::new(),
        find_matches: Vec::new(),
        find_index: 0,
        find_forward: false,
        outline,
        sidebar_open: false,
        thumbs_open: false,
        thumbs: Vec::new(),
        continuous: false,
        scroll: ScrollHandle::new(),
        page_images: Vec::new(),
        page_rendering: Vec::new(),
        page_metrics: Vec::new(),
        page_tops: Vec::new(),
        last_scroll_y: 0.0,
        scroll_ticker: false,
        last_range: (usize::MAX, usize::MAX),
        transform: None,
        rendering: false,
        pending: false,
        error: None,
        mode: Mode::Select,
        selection: None,
        strokes: Vec::new(),
        highlights: Vec::new(),
        carets: Vec::new(),
        stamps: Vec::new(),
        undo: Vec::new(),
        draft: None,
        status: None,
        last_click: None,
        focus_handle: None,
    })
}

fn pick_lines<'a>(lines: &'a [PageLine], rect: [f32; 4]) -> Vec<&'a PageLine> {
    let [x0, y0, x1, y1] = rect;
    let (x0, y0, x1, y1) = (x0 - 0.5, y0 - 0.5, x1 + 0.5, y1 + 0.5);
    let mut picked: Vec<&PageLine> = lines
        .iter()
        .filter(|line| {
            let [lx0, ly0, lx1, ly1] = line.bbox;
            lx1 >= x0 && lx0 <= x1 && ly1 >= y0 && ly0 <= y1
        })
        .collect();
    if picked.is_empty() && (x1 - x0) < 3.0 && (y1 - y0) < 3.0 {
        let (cx, cy) = ((x0 + x1) / 2.0, (y0 + y1) / 2.0);
        if let Some(line) = lines.iter().min_by(|a, b| {
            let da =
                (a.bbox[0] + a.bbox[2] - 2.0 * cx).abs() + (a.bbox[1] + a.bbox[3] - 2.0 * cy).abs();
            let db =
                (b.bbox[0] + b.bbox[2] - 2.0 * cx).abs() + (b.bbox[1] + b.bbox[3] - 2.0 * cy).abs();
            da.total_cmp(&db)
        }) {
            picked.push(line);
        }
    }
    picked
}

fn collect_outline(items: &[OutlineItem], depth: usize, rows: &mut Vec<OutlineRow>) {
    for item in items {
        rows.push(OutlineRow {
            title: item.title.clone(),
            page: item.page,
            depth,
        });
        collect_outline(&item.children, depth + 1, rows);
    }
}

fn snap_caret_x(lines: &[PageLine], point: (f32, f32)) -> f32 {
    let cells = lines.iter().collect::<Vec<_>>();
    let groups = group_lines(cells);
    let mut best: Option<(f32, &Vec<&PageLine>)> = None;
    for group in &groups {
        let (mut bottom, mut top) = (f32::MAX, f32::MIN);
        for cell in group {
            bottom = bottom.min(cell.bbox[1]);
            top = top.max(cell.bbox[3]);
        }
        let distance = ((bottom + top) / 2.0 - point.1).abs();
        if best.as_ref().is_none_or(|(current, _)| distance < *current) {
            best = Some((distance, group));
        }
    }
    let Some((distance, group)) = best else {
        return point.0;
    };
    let (mut bottom, mut top) = (f32::MAX, f32::MIN);
    for cell in group {
        bottom = bottom.min(cell.bbox[1]);
        top = top.max(cell.bbox[3]);
    }
    if distance > (top - bottom).max(1.0) * 2.0 {
        return point.0;
    }
    let mut snapped = point.0;
    let mut best_distance = f32::MAX;
    for cell in group {
        for edge in [cell.bbox[0], cell.bbox[2]] {
            let distance = (edge - point.0).abs();
            if distance < best_distance {
                best_distance = distance;
                snapped = edge;
            }
        }
    }
    snapped
}

fn group_lines<'a>(picked: Vec<&'a PageLine>) -> Vec<Vec<&'a PageLine>> {
    let mut groups: Vec<Vec<&PageLine>> = Vec::new();
    for cell in picked {
        let mid = (cell.bbox[1] + cell.bbox[3]) / 2.0;
        let height = (cell.bbox[3] - cell.bbox[1]).max(1.0);
        match groups.last_mut() {
            Some(group) => {
                let last = group[0];
                let last_mid = (last.bbox[1] + last.bbox[3]) / 2.0;
                let last_height = (last.bbox[3] - last.bbox[1]).max(1.0);
                if (mid - last_mid).abs() <= last_height.max(height) * 0.6 {
                    group.push(cell);
                } else {
                    groups.push(vec![cell]);
                }
            }
            None => groups.push(vec![cell]),
        }
    }
    groups
}

fn group_text(group: &[&PageLine]) -> String {
    let mut text = String::new();
    let mut previous: Option<&PageLine> = None;
    for cell in group {
        if let Some(prev) = previous {
            let height = (prev.bbox[3] - prev.bbox[1]).max(1.0);
            if cell.bbox[0] - prev.bbox[2] > height * 0.18 && !text.ends_with(' ') {
                text.push(' ');
            }
        }
        text.push_str(&cell.text);
        previous = Some(cell);
    }
    text
}

fn select_text(lines: &[PageLine], rect: [f32; 4]) -> (String, usize) {
    let groups = group_lines(pick_lines(lines, rect));
    let mut text = String::new();
    for group in &groups {
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str(&group_text(group));
    }
    (text, groups.len())
}

fn render_raster(document: &Document, page: &PageInfo, dpi: f32) -> Result<Raster, String> {
    render_page(document, page, dpi, true)
}

/// Bitmap only: skips glyph cells, widgets and links, which is all a thumbnail
/// or a page in the continuous view needs.
fn render_page_image(document: &Document, page: &PageInfo, dpi: f32) -> Result<Raster, String> {
    render_page(document, page, dpi, false)
}

fn render_page(
    document: &Document,
    page: &PageInfo,
    dpi: f32,
    details: bool,
) -> Result<Raster, String> {
    let mut interpreter =
        Interpreter::for_page(document, page.object_id, page.index, page.page_box.clone());
    interpreter
        .run_page(document, page.object_id)
        .map_err(|error| format!("page {}: {error}", page.index))?;
    let search = torcular_content::FontSearch::default();
    let _ = interpreter.run_annotations(document, page.object_id, &search);
    let (layout, list) = interpreter.finish_page();
    let mut cells: Vec<PageLine> = Vec::new();
    for (bbox, glyph) in layout.bboxes.iter().zip(&layout.glyphs).filter(|_| details) {
        let text = layout.text(glyph.text);
        if text.is_empty() || text.chars().all(char::is_control) {
            continue;
        }
        cells.push(PageLine {
            bbox: [
                bbox.left as f32 / 1_000_000.0,
                bbox.bottom as f32 / 1_000_000.0,
                bbox.right as f32 / 1_000_000.0,
                bbox.top as f32 / 1_000_000.0,
            ],
            text,
        });
    }
    let lines = cells;
    let viewport = torcular_render::Viewport::from_page_box(&page.page_box, dpi);
    let pixmap = torcular_render::render(&list, &viewport).map_err(|error| error.to_string())?;
    let (width, height) = (pixmap.width(), pixmap.height());
    let mut rgba = Vec::with_capacity((width * height * 4) as usize);
    for pixel in pixmap.data().chunks_exact(4) {
        let alpha = u32::from(pixel[3]);
        if alpha == 0 || alpha == 255 {
            rgba.extend_from_slice(pixel);
        } else {
            let scale =
                |channel: u8| ((u32::from(channel) * 255 + alpha / 2) / alpha).min(255) as u8;
            rgba.extend_from_slice(&[scale(pixel[0]), scale(pixel[1]), scale(pixel[2]), pixel[3]]);
        }
    }
    let widgets = torcular_write::annotation::page_widgets(document, page.index, page.object_id)
        .into_iter()
        .filter(|_| details)
        .filter_map(|widget| {
            let name = widget.name.clone()?;
            if widget.hidden {
                return None;
            }
            let rect = widget.rect?;
            let value = match &widget.value {
                torcular_write::annotation::FieldValueKind::Text(text) => text.clone(),
                torcular_write::annotation::FieldValueKind::Empty => String::new(),
                _ => String::new(),
            };
            Some(FormWidget {
                name,
                rect: [
                    rect[0] as f32,
                    rect[1] as f32,
                    rect[2] as f32,
                    rect[3] as f32,
                ],
                read_only: widget.read_only,
                value,
            })
        })
        .collect();
    let links = torcular_content::document_links(document)
        .into_iter()
        .filter(|_| details)
        .filter(|link| link.page == page.index)
        .map(|link| {
            let point = |value: i64| value as f32 / 1_000_000.0;
            LinkBox {
                rect: [
                    point(link.rect.left),
                    point(link.rect.bottom),
                    point(link.rect.right),
                    point(link.rect.top),
                ],
                target: link.target,
            }
        })
        .collect();
    Ok(Raster {
        rgba,
        width,
        height,
        lines,
        widgets,
        links,
        transform: viewport.transform(),
    })
}

impl Viewer {
    fn pixels_per_point(&self) -> f32 {
        self.dpi / 72.0
    }

    fn to_points(&self, local: (f32, f32), origin: (f32, f32)) -> (f32, f32) {
        let Some(transform) = self.transform.and_then(|t| t.invert()) else {
            return (0.0, 0.0);
        };
        let mut point = tiny_skia::Point::from_xy(local.0 - origin.0, local.1 - origin.1);
        transform.map_point(&mut point);
        (point.x, point.y)
    }

    fn set_raster(&mut self, raster: Raster) {
        let buffer = match RgbaImage::from_raw(raster.width, raster.height, raster.rgba) {
            Some(buffer) => buffer,
            None => {
                self.error = Some("page bitmap size mismatch".to_string());
                return;
            }
        };
        let cached = CachedPage {
            page: self.pages[self.page].index,
            dpi: self.dpi,
            image: Arc::new(RenderImage::new(vec![Frame::new(buffer)])),
            shown_width: raster.width as f32,
            shown_height: raster.height as f32,
            lines: raster.lines,
            widgets: raster.widgets,
            links: raster.links,
            transform: raster.transform,
        };
        self.apply_cached(cached.clone());
        self.cache.retain(|entry| {
            entry.page != cached.page || (entry.dpi - cached.dpi).abs() > f32::EPSILON
        });
        self.cache.push(cached);
        while self.cache.len() > 3 {
            self.cache.remove(0);
        }
    }

    fn apply_cached(&mut self, cached: CachedPage) {
        self.image = Some(cached.image);
        self.shown_width = cached.shown_width;
        self.shown_height = cached.shown_height;
        self.lines = cached.lines;
        self.widgets = cached.widgets;
        self.links = cached.links;
        self.transform = Some(cached.transform);
        self.error = None;
    }

    fn cached_page(&self, page: u32, dpi: f32) -> Option<CachedPage> {
        self.cache
            .iter()
            .rev()
            .find(|entry| entry.page == page && (entry.dpi - dpi).abs() < 0.01)
            .cloned()
    }

    fn load_path(&mut self, path: String, cx: &mut Context<Self>) {
        let focus = self.focus_handle.clone();
        match open(&path, None) {
            Ok(viewer) => {
                *self = viewer;
                self.focus_handle = focus;
                self.status = Some(format!("opened {path}"));
                self.request_render(cx);
            }
            Err(error) => self.status = Some(format!("open failed: {error}")),
        }
        cx.notify();
    }

    fn prompt_open(&mut self, cx: &mut Context<Self>) {
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(SharedString::from("Open")),
        });
        cx.spawn(async move |this, cx| {
            let result = receiver.await;
            this.update(cx, |this, cx| match result {
                Ok(Ok(Some(paths))) => {
                    if let Some(path) = paths.into_iter().next() {
                        this.load_path(path.to_string_lossy().into_owned(), cx);
                    }
                }
                Ok(Ok(None)) => {}
                Ok(Err(error)) => this.status = Some(format!("open failed: {error}")),
                Err(error) => this.status = Some(format!("open failed: {error}")),
            })
            .ok();
        })
        .detach();
    }

    fn request_render(&mut self, cx: &mut Context<Self>) {
        if self.rendering {
            self.pending = true;
            return;
        }
        let Some(page) = self.pages.get(self.page).cloned() else {
            return;
        };
        if let Some(cached) = self.cached_page(page.index, self.dpi) {
            eprintln!(
                "torcular-gui: page {} at {:.0} dpi from cache",
                page.index, self.dpi
            );
            self.apply_cached(cached);
            self.rendering = false;
            self.pending = false;
            self.after_render(cx);
            cx.notify();
            return;
        }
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
                        Ok(raster) => {
                            this.set_raster(raster);
                            this.after_render(cx);
                        }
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
            if self.editing.is_some() {
                self.commit_edit();
                self.save_annotations(cx);
            }
            self.page = next;
            self.selection = None;
            self.draft = None;
            self.find_matches.clear();
            self.find_index = 0;
            self.request_render(cx);
            if self.thumbs_open {
                self.request_thumbnails(cx);
            }
            cx.notify();
        }
    }

    fn zoom(&mut self, factor: f32, cx: &mut Context<Self>) {
        self.dpi = (self.dpi * factor).clamp(36.0, 288.0);
        if self.continuous {
            self.refresh_page_metrics();
        }
        self.request_render(cx);
        cx.notify();
    }

    /// Nearest glyph edge in the line under the click, so a selection starts
    /// and ends on character boundaries instead of cutting through a glyph.
    fn snap_caret_x(&self, point: (f32, f32)) -> f32 {
        snap_caret_x(&self.lines, point)
    }

    fn begin_drag(&mut self, point: (f32, f32)) {
        self.last_click = Some(point);
        self.status = Some(format!("click at ({:.1}, {:.1}) pt", point.0, point.1));
        match self.mode {
            Mode::Select => {
                let anchor = (self.snap_caret_x(point), point.1);
                self.selection = Some(Selection::new(anchor));
            }
            Mode::Ink => self.draft = Some(vec![point]),
            Mode::Caret => {
                self.carets.push(CaretMark {
                    page: self.pages[self.page].index,
                    rect: [point.0 - 5.0, point.1 - 8.0, point.0 + 5.0, point.1 + 8.0],
                });
                self.undo.push(UndoStep::Caret);
                self.status = Some("caret placed, Save to write".to_string());
            }
            Mode::Stamp => {
                self.stamps.push(StampMark {
                    page: self.pages[self.page].index,
                    rect: [point.0 - 60.0, point.1 - 20.0, point.0 + 60.0, point.1 + 20.0],
                    text: "DRAFT".to_string(),
                });
                self.undo.push(UndoStep::Stamp);
                self.status = Some("DRAFT stamp placed, Save to write".to_string());
            }
        }
    }

    fn drag_to(&mut self, point: (f32, f32)) {
        let page_width = self.shown_width / self.pixels_per_point();
        let page_height = self.shown_height / self.pixels_per_point();
        let point = (
            point.0.clamp(0.0, page_width),
            point.1.clamp(0.0, page_height),
        );
        match self.mode {
            Mode::Select => {
                let snapped = self.snap_caret_x(point);
                if let Some(selection) = &mut self.selection {
                    selection.cursor = (snapped, point.1);
                }
            }
            Mode::Ink => {
                if let Some(draft) = &mut self.draft {
                    if let Some(last) = draft.last() {
                        if (last.0 - point.0).hypot(last.1 - point.1) >= 1.0 {
                            draft.push(point);
                        }
                    } else {
                        draft.push(point);
                    }
                }
            }
            Mode::Caret | Mode::Stamp => {}
        }
    }

    fn end_drag(&mut self) {
        match self.mode {
            Mode::Select => {
                let Some(selection) = &mut self.selection else {
                    return;
                };
                let rect = selection.rect();
                let groups = group_lines(pick_lines(&self.lines, rect));
                let mut text = String::new();
                let mut rects = Vec::new();
                for group in &groups {
                    if !text.is_empty() {
                        text.push('\n');
                    }
                    text.push_str(&group_text(group));
                    let mut bbox = group[0].bbox;
                    for cell in group {
                        bbox[0] = bbox[0].min(cell.bbox[0]);
                        bbox[1] = bbox[1].min(cell.bbox[1]);
                        bbox[2] = bbox[2].max(cell.bbox[2]);
                        bbox[3] = bbox[3].max(cell.bbox[3]);
                    }
                    // Keep the band to the glyph ink: the line pitch then
                    // supplies the blank between highlighted rows.
                    rects.push(bbox);
                }
                eprintln!(
                    "torcular-gui: selection {} line(s) {} chars",
                    rects.len(),
                    text.chars().count()
                );
                selection.text = text;
                selection.rects = rects;
            }
            Mode::Caret | Mode::Stamp => {}
            Mode::Ink => {
                if let Some(draft) = self.draft.take() {
                    if draft.len() >= 2 {
                        eprintln!("torcular-gui: ink stroke {} points", draft.len());
                        self.strokes.push(InkStroke {
                            page: self.pages[self.page].index,
                            points: draft,
                        });
                        self.undo.push(UndoStep::Stroke);
                    }
                }
            }
        }
    }

    /// Rectangles of every occurrence of the query on the loaded page, one
    /// per matched glyph run.  Matching is case-insensitive and runs per text
    /// line, which is how a reader's find works for simple queries.
    fn find_matches_in(&self, query: &str) -> Vec<[f32; 4]> {
        let needle = query.to_lowercase();
        let mut rects = Vec::new();
        if needle.is_empty() {
            return rects;
        }
        for group in group_lines(self.lines.iter().collect()) {
            let mut text = String::new();
            let mut spans: Vec<(usize, usize, [f32; 4])> = Vec::new();
            for cell in &group {
                let start = text.len();
                text.push_str(&cell.text);
                spans.push((start, text.len(), cell.bbox));
            }
            let haystack = text.to_lowercase();
            let mut offset = 0;
            while let Some(position) = haystack[offset..].find(&needle) {
                let start = offset + position;
                let end = start + needle.len();
                let mut union: Option<[f32; 4]> = None;
                for (span_start, span_end, bbox) in &spans {
                    if *span_end > start && *span_start < end {
                        union = Some(match union {
                            None => *bbox,
                            Some(current) => [
                                current[0].min(bbox[0]),
                                current[1].min(bbox[1]),
                                current[2].max(bbox[2]),
                                current[3].max(bbox[3]),
                            ],
                        });
                    }
                }
                if let Some(rect) = union {
                    rects.push(rect);
                }
                offset = end.max(start + 1);
                if offset >= haystack.len() {
                    break;
                }
            }
        }
        rects
    }

    fn refresh_find(&mut self) {
        self.find_matches = self.find_matches_in(&self.find_query);
        self.find_index = 0;
        self.find_forward = false;
        let page = self.pages[self.page].index;
        if self.find_query.is_empty() {
            self.status = None;
        } else if self.find_matches.is_empty() {
            self.status = Some(format!("find: no match on page {page}"));
        } else {
            self.status = Some(format!(
                "find: {} match(es) on page {page}",
                self.find_matches.len()
            ));
        }
    }

    fn find_next(&mut self, cx: &mut Context<Self>) {
        if self.find_query.is_empty() {
            return;
        }
        if !self.find_matches.is_empty() {
            self.find_index = (self.find_index + 1) % self.find_matches.len();
            self.status = Some(format!(
                "find: match {}/{} on page {}",
                self.find_index + 1,
                self.find_matches.len(),
                self.pages[self.page].index
            ));
            cx.notify();
            return;
        }
        if self.page + 1 < self.pages.len() {
            self.find_forward = true;
            self.status = Some("find: searching forward".to_string());
            self.step(1, cx);
        } else {
            self.status = Some("find: no match to the end".to_string());
            cx.notify();
        }
    }

    /// Runs after a page bitmap is applied: continues a forward search that
    /// started on an earlier page.
    fn after_render(&mut self, cx: &mut Context<Self>) {
        if !self.find_forward || self.find_query.is_empty() {
            return;
        }
        let matches = self.find_matches_in(&self.find_query);
        if matches.is_empty() {
            if self.page + 1 < self.pages.len() {
                self.step(1, cx);
            } else {
                self.find_forward = false;
                self.status = Some("find: no match to the end".to_string());
            }
        } else {
            self.find_forward = false;
            let count = matches.len();
            self.find_matches = matches;
            self.find_index = 0;
            self.status = Some(format!(
                "find: {count} match(es) on page {}",
                self.pages[self.page].index
            ));
        }
    }

    fn jump_to_page(&mut self, page_index: u32, cx: &mut Context<Self>) {
        let Some(position) = self
            .pages
            .iter()
            .position(|info| info.index == page_index)
        else {
            return;
        };
        if position != self.page {
            self.page = position;
            self.selection = None;
            self.draft = None;
            self.find_matches.clear();
            self.find_index = 0;
            self.request_render(cx);
        }
        if self.thumbs_open {
            self.request_thumbnails(cx);
        }
        cx.notify();
    }

    fn refresh_page_metrics(&mut self) {
        self.page_metrics.clear();
        self.page_tops.clear();
        let mut y = 0.0;
        for info in &self.pages {
            let viewport = torcular_render::Viewport::from_page_box(&info.page_box, self.dpi);
            let width = viewport.pixel_width() as f32;
            let height = viewport.pixel_height() as f32;
            self.page_tops.push(y);
            self.page_metrics.push((width, height));
            y += height + PAGE_GAP;
        }
    }

    fn set_continuous(&mut self, on: bool, cx: &mut Context<Self>) {
        self.continuous = on;
        if on {
            self.refresh_page_metrics();
            self.page_images
                .retain(|(_, dpi, _)| (*dpi - self.dpi).abs() < 0.5);
            if !self.scroll_ticker {
                self.scroll_ticker = true;
                self.start_scroll_ticker(cx);
            }
        } else {
            self.scroll_ticker = false;
        }
        self.status = Some(if on {
            "continuous scrolling; click a page to focus it".to_string()
        } else {
            "paged view".to_string()
        });
        cx.notify();
    }

    /// Scrolling only translates the existing frame, so nothing would ask for
    /// the pages that scrolled into view.  Poll the scroll offset while the
    /// continuous view is on and repaint when it moves.
    fn start_scroll_ticker(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| loop {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(100))
                .await;
            let keep = this
                .update(cx, |this, cx| {
                    if !this.continuous {
                        return false;
                    }
                    let y = f32::from(this.scroll.offset().y);
                    if (y - this.last_scroll_y).abs() > 0.5 {
                        this.last_scroll_y = y;
                        cx.notify();
                    }
                    true
                })
                .unwrap_or(false);
            if !keep {
                break;
            }
        })
        .detach();
    }

    /// Renders the pages needed by the continuous view, one task per page.
    fn request_page_images(&mut self, first: usize, last: usize, cx: &mut Context<Self>) {
        for position in first..=last.min(self.pages.len().saturating_sub(1)) {
            let info = self.pages[position].clone();
            if self
                .page_images
                .iter()
                .any(|(page, dpi, _)| *page == info.index && (*dpi - self.dpi).abs() < 0.5)
            {
                continue;
            }
            if self.page_rendering.contains(&info.index) {
                continue;
            }
            self.page_rendering.push(info.index);
            let document = self.document.clone();
            let dpi = self.dpi;
            let page_index = info.index;
            let render_info = info.clone();
            let task = cx
                .background_executor()
                .spawn(async move { render_page_image(&document, &render_info, dpi) });
            cx.spawn(async move |this, cx| {
                let result = task.await;
                this.update(cx, |this, cx| {
                    this.page_rendering.retain(|page| *page != page_index);
                    if let Ok(raster) = result {
                        if let Some(buffer) =
                            RgbaImage::from_raw(raster.width, raster.height, raster.rgba)
                        {
                            this.page_images.retain(|(page, rendered_dpi, _)| {
                                !(*page == page_index && (*rendered_dpi - dpi).abs() < 0.5)
                            });
                            this.page_images.push((
                                page_index,
                                dpi,
                                Arc::new(RenderImage::new(vec![Frame::new(buffer)])),
                            ));
                            cx.notify();
                        }
                    }
                })
                .ok();
            })
            .detach();
        }
    }

    fn render_continuous(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        if self.page_metrics.len() != self.pages.len() {
            self.refresh_page_metrics();
        }
        if !self.scroll_ticker {
            self.scroll_ticker = true;
            self.start_scroll_ticker(cx);
        }
        let viewport_height = f32::from(window.viewport_size().height).max(1.0);
        let offset_y = f32::from(self.scroll.offset().y).max(0.0);
        let last_page = self.pages.len().saturating_sub(1);
        let mut first = last_page;
        for position in 0..self.pages.len() {
            if self.page_tops[position] + self.page_metrics[position].1 >= offset_y {
                first = position;
                break;
            }
        }
        let mut last = first;
        for position in (first..self.pages.len()).rev() {
            if self.page_tops[position] <= offset_y + viewport_height {
                last = position;
                break;
            }
        }
        if last < first {
            last = first;
        }
        if (first, last) != self.last_range {
            eprintln!(
                "torcular-gui: continuous offset={offset_y:.1} viewport={viewport_height:.1} visible={first}..={last} content={:.1} max_offset={:?}",
                self.page_tops[last_page] + self.page_metrics[last_page].1,
                self.scroll.max_offset()
            );
            self.last_range = (first, last);
        }
        let render_first = first
            .saturating_sub(1)
            .min(self.page.saturating_sub(2));
        let render_last = (last + 1).max(self.page + 2).min(last_page);
        self.request_page_images(render_first, render_last, cx);
        let focused_first = self.page.saturating_sub(2);
        let focused_last = (self.page + 2).min(last_page);
        self.request_page_images(focused_first, focused_last, cx);
        let keep_first = first.saturating_sub(3) as u32;
        let keep_last = self.pages[(last + 3).min(last_page)].index;
        self.page_images
            .retain(|(page, _, _)| *page >= keep_first && *page <= keep_last);
        let current_index = self.pages[self.page].index;
        let mut column = div().flex().flex_col().items_center().gap(px(PAGE_GAP));
        if render_first > 0 {
            column = column.child(div().h(px(self.page_tops[render_first])));
        }
        for position in render_first..=render_last {
            let info = self.pages[position].clone();
            let (width, height) = self.page_metrics[position];
            let page_index = info.index;
            let current = page_index == current_index;
            let image = self
                .page_images
                .iter()
                .find(|(page, dpi, _)| *page == page_index && (*dpi - self.dpi).abs() < 0.5)
                .map(|(_, _, image)| image.clone());
            let page = div()
                .id(SharedString::from(format!("continuous-{page_index}")))
                .relative()
                .w(px(width))
                .h(px(height))
                .bg(rgb(0xffffff))
                .border_1()
                .border_color(if current {
                    rgb(0x4a8cff)
                } else {
                    rgb(0x3a3a44)
                })
                .children(
                    image
                        .map(|image| img(image).absolute().top_0().left_0().w(px(width)).h(px(height)).object_fit(ObjectFit::Fill)),
                )
                .child(
                    div()
                        .absolute()
                        .left_0()
                        .top_0()
                        .px_1()
                        .bg(rgb(0xd8d8d8))
                        .text_color(rgb(0x202020))
                        .text_xs()
                        .child(SharedString::from(format!("{page_index}"))),
                )
                .on_click(cx.listener(move |this, _, _, cx| this.jump_to_page(page_index, cx)));
            column = column.child(page);
        }
        let content_height = self.page_tops[render_last] + self.page_metrics[render_last].1 + PAGE_GAP;
        let total_height = self.page_tops[last_page] + self.page_metrics[last_page].1 + PAGE_GAP;
        let tail = (total_height - content_height).max(0.0);
        if tail > 0.0 {
            column = column.child(div().h(px(tail)));
        }
        div()
            .flex_1()
            .min_h(px(0.0))
            .id("continuous-scroll")
            .track_scroll(&self.scroll)
            .overflow_scroll()
            .py_2()
            .child(column)
    }

    /// Renders low-dpi thumbnails for the pages around the current one.  Older
    /// pages keep their bitmaps, so scrolling back is instant.
    fn request_thumbnails(&mut self, cx: &mut Context<Self>) {
        const RADIUS: u32 = 8;
        const THUMB_DPI: f32 = 24.0;
        let current = self.pages[self.page].index;
        let last = self.pages.len() as u32;
        let start = current.saturating_sub(RADIUS).max(1);
        let end = current.saturating_add(RADIUS).min(last);
        for index in start..=end {
            if self.thumbs.iter().any(|(page, _)| *page == index) {
                continue;
            }
            let Some(info) = self.pages.iter().find(|info| info.index == index).cloned() else {
                continue;
            };
            let document = self.document.clone();
            let task = cx
                .background_executor()
                .spawn(async move { render_page_image(&document, &info, THUMB_DPI) });
            cx.spawn(async move |this, cx| {
                let result = task.await;
                this.update(cx, |this, cx| {
                    if let Ok(raster) = result {
                        if let Some(buffer) =
                            RgbaImage::from_raw(raster.width, raster.height, raster.rgba)
                        {
                            this.thumbs
                                .push((index, Arc::new(RenderImage::new(vec![Frame::new(buffer)]))));
                            cx.notify();
                        }
                    }
                })
                .ok();
            })
            .detach();
        }
    }

    fn jump_outline(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(row) = self.outline.get(index).cloned() else {
            return;
        };
        match row.page {
            Some(page) => {
                self.jump_to_page(page, cx);
                self.status = Some(format!("outline: {}", row.title));
            }
            None => {
                self.status = Some(format!("outline: {} has no page target", row.title));
            }
        }
        cx.notify();
    }

    fn hit_link(&self, point: (f32, f32)) -> Option<usize> {
        self.links.iter().position(|link| {
            point.0 >= link.rect[0]
                && point.0 <= link.rect[2]
                && point.1 >= link.rect[1]
                && point.1 <= link.rect[3]
        })
    }

    fn follow_link(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(link) = self.links.get(index).cloned() else {
            return;
        };
        match &link.target {
            LinkTarget::Page(page) => {
                match self.pages.iter().position(|info| info.index == *page) {
                    Some(position) => {
                        if position != self.page {
                            self.page = position;
                            self.selection = None;
                            self.draft = None;
                            self.request_render(cx);
                        }
                        self.status = Some(format!("link: page {page}"));
                    }
                    None => self.status = Some(format!("link: page {page} is not in the file")),
                }
            }
            LinkTarget::Uri(uri) => {
                cx.open_url(uri);
                self.status = Some(format!("link: {uri}"));
            }
            target => self.status = Some(format!("link: unsupported target {target:?}")),
        }
        cx.notify();
    }

    fn highlight_selection(&mut self, cx: &mut Context<Self>) {
        let Some(selection) = self.selection.take() else {
            self.status = Some("select text before highlighting".to_string());
            cx.notify();
            return;
        };
        if selection.rects.is_empty() {
            self.status = Some("select text before highlighting".to_string());
            cx.notify();
            return;
        }
        let lines = selection.rects.len();
        self.highlights.push(HighlightMark {
            page: self.pages[self.page].index,
            rects: selection.rects,
        });
        self.undo.push(UndoStep::Highlight);
        self.status = Some(format!("highlighted {lines} line(s), Save to write"));
        cx.notify();
    }

    fn hit_widget(&self, point: (f32, f32)) -> Option<usize> {
        self.widgets.iter().position(|widget| {
            !widget.read_only
                && point.0 >= widget.rect[0]
                && point.0 <= widget.rect[2]
                && point.1 >= widget.rect[1]
                && point.1 <= widget.rect[3]
        })
    }

    fn commit_edit(&mut self) {
        let Some(index) = self.editing.take() else {
            return;
        };
        let value = std::mem::take(&mut self.edit_buffer);
        let name = match self.widgets.get(index) {
            Some(widget) => widget.name.clone(),
            None => return,
        };
        let previous = self
            .form_values
            .iter()
            .find(|(slot, _)| slot == &name)
            .map(|(_, value)| value.clone());
        if let Some(existing) = self.form_values.iter_mut().find(|(slot, _)| slot == &name) {
            existing.1 = value.clone();
        } else {
            self.form_values.push((name.clone(), value.clone()));
        }
        self.undo.push(UndoStep::Field {
            name: name.clone(),
            previous,
        });
        let shared = self
            .widgets
            .iter()
            .filter(|widget| widget.name == name)
            .count();
        if shared > 1 {
            self.status = Some(format!(
                "field {name} = {value:?} (all {shared} boxes share /V)"
            ));
        } else {
            self.status = Some(format!("field {name} = {value:?}"));
        }
    }

    fn copy_selection(&mut self, cx: &mut Context<Self>) {
        if let Some(selection) = &self.selection {
            if !selection.text.is_empty() {
                cx.write_to_clipboard(ClipboardItem::new_string(selection.text.clone()));
                self.status = Some(format!("copied {} line(s)", selection.rects.len()));
            }
        }
        cx.notify();
    }

    fn edit_output_path(&self) -> std::path::PathBuf {
        let base = std::env::var_os("XDG_DATA_HOME")
            .map(std::path::PathBuf::from)
            .or_else(|| {
                std::env::var_os("HOME")
                    .map(|home| std::path::PathBuf::from(home).join(".local/share"))
            })
            .unwrap_or_else(|| std::path::PathBuf::from("."));
        let stem = std::path::Path::new(&self.path)
            .file_stem()
            .map(|stem| stem.to_string_lossy().to_string())
            .unwrap_or_else(|| "document".to_string());
        base.join("torcular/edits")
            .join(format!("{stem}.edited.pdf"))
    }

    fn save_annotations(&mut self, cx: &mut Context<Self>) {
        if self.strokes.is_empty()
            && self.highlights.is_empty()
            && self.carets.is_empty()
            && self.stamps.is_empty()
            && self.form_values.is_empty()
        {
            self.status = Some("nothing to save".to_string());
            cx.notify();
            return;
        }
        let bytes = match std::fs::read(&self.path) {
            Ok(bytes) => bytes,
            Err(error) => {
                self.status = Some(format!("read failed: {error}"));
                cx.notify();
                return;
            }
        };
        let file = PdfFile::from_bytes(bytes);
        let strokes = self.strokes.clone();
        let highlights = self.highlights.clone();
        let carets = self.carets.clone();
        let stamps = self.stamps.clone();
        let output = self.edit_output_path();
        if let Some(parent) = output.parent() {
            if let Err(error) = std::fs::create_dir_all(parent) {
                self.status = Some(format!("mkdir {} failed: {error}", parent.display()));
                cx.notify();
                return;
            }
        }
        let fields = self.form_values.clone();
        let result = torcular_write::annotation::write_with_edit(&file, false, |document| {
            for (name, value) in &fields {
                torcular_write::formfill::fill_text_field(document, name, value)?;
            }
            for stroke in &strokes {
                let mut x0 = f32::MAX;
                let mut y0 = f32::MAX;
                let mut x1 = f32::MIN;
                let mut y1 = f32::MIN;
                for (x, y) in &stroke.points {
                    x0 = x0.min(*x);
                    y0 = y0.min(*y);
                    x1 = x1.max(*x);
                    y1 = y1.max(*y);
                }
                let spec = torcular_write::annotation::InkAnnotation {
                    page: stroke.page,
                    rect: [x0 - 4.0, y0 - 4.0, x1 + 4.0, y1 + 4.0],
                    strokes: vec![stroke.points.iter().map(|(x, y)| [*x, *y]).collect()],
                    ..Default::default()
                };
                torcular_write::annotation::create_ink_annotation(document, &spec)?;
            }
            for mark in &highlights {
                let spec = torcular_write::annotation::HighlightAnnotation {
                    page: mark.page,
                    rects: mark.rects.clone(),
                    color: [1.0, 1.0, 0.0],
                    opacity: 0.4,
                    contents: None,
                };
                torcular_write::annotation::create_highlight_annotation(document, &spec)?;
            }
            for mark in &carets {
                let spec = torcular_write::annotation::CaretAnnotation {
                    page: mark.page,
                    rect: mark.rect,
                    ..Default::default()
                };
                torcular_write::annotation::create_caret_annotation(document, &spec)?;
            }
            for mark in &stamps {
                let spec = torcular_write::annotation::TextStampAnnotation {
                    page: mark.page,
                    rect: mark.rect,
                    text: mark.text.clone(),
                    ..Default::default()
                };
                torcular_write::annotation::create_text_stamp_annotation(document, &spec)?;
            }
            Ok(())
        });
        match result {
            Ok(bytes) => match std::fs::write(&output, bytes) {
                Ok(()) => {
                    eprintln!("torcular-gui: saved {}", output.display());
                    self.status = Some(format!("saved {}", output.display()));
                }
                Err(error) => self.status = Some(format!("write failed: {error}")),
            },
            Err(error) => self.status = Some(format!("save failed: {error}")),
        }
        cx.notify();
    }
}

impl Viewer {
    fn start_edit(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(widget) = self.widgets.get(index).cloned() else {
            return;
        };
        self.editing = Some(index);
        self.edit_buffer = self
            .form_values
            .iter()
            .find(|(name, _)| name == &widget.name)
            .map(|(_, value)| value.clone())
            .unwrap_or_else(|| widget.value.clone());
        let shared = self
            .widgets
            .iter()
            .filter(|other| other.name == widget.name)
            .count();
        self.status = Some(format!(
            "edit {} (box {}/{}): {}",
            widget.name,
            index + 1,
            shared,
            self.edit_buffer
        ));
        cx.notify();
    }

    fn edit_next_field(&mut self, delta: isize, cx: &mut Context<Self>) {
        let count = self.widgets.len();
        if count == 0 {
            return;
        }
        let mut index = match self.editing {
            Some(current) => current as isize + delta,
            None => 0,
        };
        for _ in 0..count {
            let wrapped = index.rem_euclid(count as isize) as usize;
            if !self.widgets[wrapped].read_only {
                self.start_edit(wrapped, cx);
                return;
            }
            index += delta;
        }
    }

    fn undo(&mut self, cx: &mut Context<Self>) {
        match self.undo.pop() {
            Some(UndoStep::Stroke) => {
                self.strokes.pop();
                self.status = Some("undid ink stroke".to_string());
            }
            Some(UndoStep::Highlight) => {
                self.highlights.pop();
                self.status = Some("undid highlight".to_string());
            }
            Some(UndoStep::Caret) => {
                self.carets.pop();
                self.status = Some("undid caret".to_string());
            }
            Some(UndoStep::Stamp) => {
                self.stamps.pop();
                self.status = Some("undid stamp".to_string());
            }
            Some(UndoStep::Field { name, previous }) => match previous {
                Some(value) => {
                    if let Some(slot) = self.form_values.iter_mut().find(|(slot, _)| slot == &name)
                    {
                        slot.1 = value.clone();
                    } else {
                        self.form_values.push((name.clone(), value.clone()));
                    }
                    self.status = Some(format!("undid {name} = {value:?}"));
                }
                None => {
                    self.form_values.retain(|(slot, _)| slot != &name);
                    self.status = Some(format!("reverted {name}"));
                }
            },
            None => self.status = Some("nothing to undo".to_string()),
        }
        cx.notify();
    }

    fn handle_key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
        if keystroke.modifiers.control || keystroke.modifiers.platform {
            match keystroke.key.as_str() {
                "s" => self.save_annotations(cx),
                "z" => self.undo(cx),
                "c" => self.copy_selection(cx),
                "f" => {
                    self.find_open = true;
                    self.refresh_find();
                    cx.notify();
                }
                "o" => self.prompt_open(cx),
                _ => {}
            }
            return;
        }
        if self.find_open {
            match keystroke.key.as_str() {
                "escape" => {
                    self.find_open = false;
                    self.find_forward = false;
                    self.find_matches.clear();
                    self.status = None;
                }
                "enter" | "return" => self.find_next(cx),
                "backspace" => {
                    self.find_query.pop();
                    self.refresh_find();
                }
                _ => {
                    if let Some(text) = &keystroke.key_char {
                        if !text.is_empty() && !text.chars().any(char::is_control) {
                            self.find_query.push_str(text);
                            self.refresh_find();
                        }
                    }
                }
            }
            cx.notify();
            return;
        }
        if self.editing.is_none() {
            match keystroke.key.as_str() {
                "pagedown" | "right" => self.step(1, cx),
                "pageup" | "left" => self.step(-1, cx),
                "home" => self.step(-(self.page as isize), cx),
                "end" => self.step((self.pages.len() - 1 - self.page) as isize, cx),
                "tab" => self.edit_next_field(1, cx),
                _ => {}
            }
            return;
        }
        match keystroke.key.as_str() {
            "escape" => {
                self.editing = None;
                self.edit_buffer.clear();
                self.status = Some("edit cancelled".to_string());
            }
            "enter" | "return" => {
                self.commit_edit();
                self.save_annotations(cx);
            }
            "backspace" => {
                self.edit_buffer.pop();
                self.status = Some(format!("edit: {}", self.edit_buffer));
            }
            "tab" => {
                self.commit_edit();
                self.save_annotations(cx);
                self.edit_next_field(1, cx);
            }
            _ => {
                if let Some(text) = &keystroke.key_char {
                    if !text.is_empty() && !text.chars().any(char::is_control) {
                        self.edit_buffer.push_str(text);
                        self.status = Some(format!("edit: {}", self.edit_buffer));
                    }
                }
            }
        }
        cx.notify();
    }
}

impl Render for Viewer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let page_number = self.pages[self.page].index;
        let mode = match self.mode {
            Mode::Select => "select",
            Mode::Ink => "ink",
            Mode::Caret => "caret",
            Mode::Stamp => "stamp",
        };
        let mut status = if self.rendering {
            "rendering...".to_string()
        } else if let Some(error) = &self.error {
            format!("error: {error}")
        } else {
            String::new()
        };
        if let Some(note) = &self.status {
            if !status.is_empty() {
                status.push_str(" · ");
            }
            status.push_str(note);
        }
        let status_text = status.clone();
        let editing_hint = self.editing.map(|index| {
            format!(
                "EDIT {}: {}",
                self.widgets
                    .get(index)
                    .map(|widget| widget.name.as_str())
                    .unwrap_or("field"),
                self.edit_buffer
            )
        });
        let label = format!(
            "{}   page {}/{} ({})   {:.0} dpi · {}   {}",
            self.title,
            self.page + 1,
            self.pages.len(),
            page_number,
            self.dpi,
            mode,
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
        let width = self.shown_width;
        let height = self.shown_height;
        let dpi = self.dpi;
        let selection_rects: Vec<[f32; 4]> = self
            .selection
            .as_ref()
            .map(|selection| selection.rects.clone())
            .unwrap_or_default();
        let outline_rows: Vec<_> = self
            .outline
            .iter()
            .enumerate()
            .map(|(index, row)| {
                let label = format!("{}{}", "  ".repeat(row.depth), row.title);
                div()
                    .id(SharedString::from(format!("outline-row-{index}")))
                    .px_1()
                    .py_1()
                    .rounded_sm()
                    .cursor_pointer()
                    .text_sm()
                    .child(SharedString::from(label))
                    .on_click(cx.listener(move |this, _, _, cx| this.jump_outline(index, cx)))
            })
            .collect();
        let thumb_rows: Vec<_> = self
            .pages
            .iter()
            .map(|info| {
                let index = info.index;
                let image = self
                    .thumbs
                    .iter()
                    .find(|(page, _)| *page == index)
                    .map(|(_, image)| image.clone());
                let current = index == page_number;
                let preview = div()
                    .w(px(110.0))
                    .h(px(156.0))
                    .bg(rgb(0x2f2f38))
                    .flex()
                    .items_center()
                    .justify_center()
                    .children(image.clone().map(|image| {
                        img(image).w_full().h_full().object_fit(ObjectFit::Contain)
                    }))
                    .children(image.is_none().then(|| SharedString::from(format!("{index}"))));
                div()
                    .id(SharedString::from(format!("thumb-{index}")))
                    .w_full()
                    .p_1()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap_1()
                    .rounded_sm()
                    .cursor_pointer()
                    .bg(if current {
                        rgb(0x35507a)
                    } else {
                        rgb(0x232329)
                    })
                    .child(preview)
                    .child(div().text_xs().child(SharedString::from(format!("{index}"))))
                    .on_click(cx.listener(move |this, _, _, cx| this.jump_to_page(index, cx)))
            })
            .collect();
        let find_rects: Vec<[f32; 4]> = if self.find_open {
            self.find_matches.clone()
        } else {
            Vec::new()
        };
        let find_active = self.find_index;
        let find_line = if self.find_matches.is_empty() {
            format!("find: {}", self.find_query)
        } else {
            format!(
                "find: {}   {}/{}",
                self.find_query,
                self.find_index + 1,
                self.find_matches.len()
            )
        };
        let caret_rects: Vec<[f32; 4]> = self
            .carets
            .iter()
            .filter(|mark| mark.page == page_number)
            .map(|mark| mark.rect)
            .collect();
        let stamp_overlays: Vec<([f32; 4], String)> = self
            .stamps
            .iter()
            .filter(|mark| mark.page == page_number)
            .map(|mark| (mark.rect, mark.text.clone()))
            .collect();
        let highlight_rects: Vec<[f32; 4]> = self
            .highlights
            .iter()
            .filter(|mark| mark.page == page_number)
            .flat_map(|mark| mark.rects.iter().copied())
            .collect();
        let mut ink_lines: Vec<Vec<(f32, f32)>> = self
            .strokes
            .iter()
            .filter(|stroke| stroke.page == page_number)
            .map(|stroke| stroke.points.clone())
            .collect();
        if let Some(draft) = &self.draft {
            ink_lines.push(draft.clone());
        }
        let entity = cx.entity();
        let paint_entity = entity.clone();
        let last_click = self.last_click;
        let transform = self.transform;
        let widgets = self.widgets.clone();
        let editing = self.editing;
        let editing_name = editing
            .and_then(|index| widgets.get(index))
            .map(|widget| widget.name.clone());
        let focus_handle = self.focus_handle.clone();
        let field_overlays: Vec<(f32, f32, f32, f32, String, bool, bool)> = widgets
            .iter()
            .enumerate()
            .filter(|(_, widget)| !widget.read_only)
            .filter_map(|(index, widget)| {
                let transform = self.transform?;
                let active = editing == Some(index);
                let text = if active {
                    Some(format!("{}|", self.edit_buffer))
                } else {
                    self.form_values
                        .iter()
                        .find(|(name, _)| name == &widget.name)
                        .map(|(_, value)| value.clone())
                        .filter(|value| !value.is_empty())
                }?;
                let mut top_left = tiny_skia::Point::from_xy(widget.rect[0], widget.rect[3]);
                let mut bottom_right = tiny_skia::Point::from_xy(widget.rect[2], widget.rect[1]);
                transform.map_point(&mut top_left);
                transform.map_point(&mut bottom_right);
                let x = top_left.x.min(bottom_right.x);
                let y = top_left.y.min(bottom_right.y);
                let box_width = (bottom_right.x - top_left.x).abs().max(1.0);
                let box_height = (bottom_right.y - top_left.y).abs().max(1.0);
                let sibling = !active && editing_name.as_deref() == Some(widget.name.as_str());
                Some((x, y, box_width, box_height, text, active, sibling))
            })
            .collect();
    let panel_width = if self.sidebar_open {
        260.0
    } else if self.thumbs_open {
        146.0
    } else {
        0.0
    };
    let mut root = div()
        .id("viewer-root")
        .flex()
        .flex_col()
        .size_full()
        .bg(rgb(0x202024))
        .text_color(rgb(0xffffff));
    if panel_width > 0.0 {
        root = root.pl(px(panel_width));
    }
        if let Some(handle) = &focus_handle {
            root = root.track_focus(handle).on_key_down(
                cx.listener(|view, event: &KeyDownEvent, _window, cx| view.handle_key(event, cx)),
            );
        }
        root.child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .px_3()
                .py_2()
                .child(
                    button("open", "Open").on_click(cx.listener(|this, _, _, cx| {
                        this.prompt_open(cx);
                    })),
                )
                .child(
                    button("prev", "Prev").on_click(cx.listener(|this, _, _, cx| {
                        this.step(-1, cx);
                    })),
                )
                .child(
                    button("next", "Next").on_click(cx.listener(|this, _, _, cx| {
                        this.step(1, cx);
                    })),
                )
                .child(
                    button("zoom-out", "-").on_click(cx.listener(|this, _, _, cx| {
                        this.zoom(1.0 / 1.25, cx);
                    })),
                )
                .child(
                    button("zoom-in", "+").on_click(cx.listener(|this, _, _, cx| {
                        this.zoom(1.25, cx);
                    })),
                )
                .child(
                    button("select", "Select").on_click(cx.listener(|this, _, _, cx| {
                        this.mode = Mode::Select;
                        cx.notify();
                    })),
                )
                .child(button("ink", "Ink").on_click(cx.listener(|this, _, _, cx| {
                    this.mode = Mode::Ink;
                    cx.notify();
                })))
                .child(
                    button("highlight", "Highlight").on_click(cx.listener(|this, _, _, cx| {
                        this.highlight_selection(cx);
                    })),
                )
                .child(button("caret", "Caret").on_click(cx.listener(|this, _, _, cx| {
                    this.mode = Mode::Caret;
                    cx.notify();
                })))
                .child(button("stamp", "Stamp").on_click(cx.listener(|this, _, _, cx| {
                    this.mode = Mode::Stamp;
                    cx.notify();
                })))
                .child(
                    button("contents", "Contents").on_click(cx.listener(|this, _, _, cx| {
                        this.sidebar_open = !this.sidebar_open;
                        if this.sidebar_open {
                            this.thumbs_open = false;
                        }
                        cx.notify();
                    })),
                )
                .child(
                    button("scroll", if self.continuous { "Paged" } else { "Scroll" }).on_click(
                        cx.listener(|this, _, _, cx| {
                            let next = !this.continuous;
                            this.set_continuous(next, cx);
                        }),
                    ),
                )
                .child(button("pages", "Pages").on_click(cx.listener(|this, _, _, cx| {
                    this.thumbs_open = !this.thumbs_open;
                    if this.thumbs_open {
                        this.sidebar_open = false;
                        this.request_thumbnails(cx);
                    }
                    cx.notify();
                })))
                .child(
                    button("copy", "Copy").on_click(cx.listener(|this, _, _, cx| {
                        this.copy_selection(cx);
                    })),
                )
                .child(
                    button("save", "Save").on_click(cx.listener(|this, _, _, cx| {
                        this.save_annotations(cx);
                    })),
                )
                .child(div().flex_1().text_lg().child(label)),
        )
        .child(
            div()
                .px_3()
                .py_1()
                .bg(rgb(0x34343a))
                .text_sm()
                .children(
                    self.find_open
                        .then(|| div().child(SharedString::from(find_line))),
                ),
        )
        .child(if self.continuous {
            self.render_continuous(window, cx)
        } else {
            div()
                .flex_1()
                .id("page-scroll")
                .overflow_scroll()
                .p_2()
                .child(
                    div()
                        .relative()
                        .w(px(width))
                        .h(px(height))
                        .children(self.image.as_ref().map(|image| {
                            img(Arc::clone(image))
                                .flex_none()
                                .object_fit(ObjectFit::Fill)
                                .absolute()
                                .top_0()
                                .left_0()
                                .w(px(width))
                                .h(px(height))
                        }))
                        .child(
                            canvas(
                                |bounds, _, _| bounds,
                                move |bounds, _, window, _cx| {
                                    let ox = f32::from(bounds.origin.x);
                                    let oy = f32::from(bounds.origin.y);
                                    if let Some(t) = transform {
                                        let map = |x: f32, y: f32| {
                                            let mut p = tiny_skia::Point::from_xy(x, y);
                                            t.map_point(&mut p);
                                            (ox + p.x, oy + p.y)
                                        };
                                        if let Some(click) = last_click {
                                            let (mx, my) = map(click.0, click.1);
                                            window.paint_quad(quad(
                                                Bounds {
                                                    origin: point(px(mx - 4.0), px(my - 4.0)),
                                                    size: size(px(8.0), px(8.0)),
                                                },
                                                px(4.0),
                                                rgb(0x30ff30),
                                                px(0.0),
                                                gpui::transparent_black(),
                                                Default::default(),
                                            ));
                                        }
                                        for (index, rect) in find_rects.iter().enumerate() {
                                            let (ax, ay) = map(rect[0], rect[3]);
                                            let (bx, by) = map(rect[2], rect[1]);
                                            window.paint_quad(quad(
                                                Bounds {
                                                    origin: point(px(ax.min(bx)), px(ay.min(by))),
                                                    size: size(
                                                        px((bx - ax).abs().max(1.0)),
                                                        px((by - ay).abs().max(1.0)),
                                                    ),
                                                },
                                                px(0.0),
                                                if index == find_active {
                                                    gpui::rgba(0xff8c0080)
                                                } else {
                                                    gpui::rgba(0xffe00059)
                                                },
                                                px(if index == find_active { 2.0 } else { 0.0 }),
                                                gpui::transparent_black(),
                                                Default::default(),
                                            ));
                                        }
                                        for rect in &highlight_rects {
                                            let (ax, ay) = map(rect[0], rect[3]);
                                            let (bx, by) = map(rect[2], rect[1]);
                                            window.paint_quad(quad(
                                                Bounds {
                                                    origin: point(px(ax.min(bx)), px(ay.min(by))),
                                                    size: size(
                                                        px((bx - ax).abs().max(1.0)),
                                                        px((by - ay).abs().max(1.0)),
                                                    ),
                                                },
                                                px(0.0),
                                                gpui::yellow().opacity(0.35),
                                                px(0.0),
                                                gpui::transparent_black(),
                                                Default::default(),
                                            ));
                                        }
                                        for rect in &selection_rects {
                                            let (ax, ay) = map(rect[0], rect[3]);
                                            let (bx, by) = map(rect[2], rect[1]);
                                            window.paint_quad(quad(
                                                Bounds {
                                                    origin: point(px(ax.min(bx)), px(ay.min(by))),
                                                    size: size(
                                                        px((bx - ax).abs().max(1.0)),
                                                        px((by - ay).abs().max(1.0)),
                                                    ),
                                                },
                                                px(2.0),
                                                gpui::blue().opacity(0.25),
                                                px(0.0),
                                                gpui::transparent_black(),
                                                Default::default(),
                                            ));
                                        }
                                        for (index, widget) in widgets.iter().enumerate() {
                                            let (ax, ay) = map(widget.rect[0], widget.rect[3]);
                                            let (bx, by) = map(widget.rect[2], widget.rect[1]);
                                            let active = editing == Some(index);
                                            window.paint_quad(quad(
                                                Bounds {
                                                    origin: point(px(ax.min(bx)), px(ay.min(by))),
                                                    size: size(
                                                        px((bx - ax).abs().max(1.0)),
                                                        px((by - ay).abs().max(1.0)),
                                                    ),
                                                },
                                                px(0.0),
                                                if active {
                                                    gpui::yellow().opacity(0.25)
                                                } else {
                                                    gpui::transparent_black()
                                                },
                                                px(1.0),
                                                if active { rgb(0xffd030) } else { rgb(0xffa500) },
                                                Default::default(),
                                            ));
                                        }
                                        for line in &ink_lines {
                                            if line.len() < 2 {
                                                continue;
                                            }
                                            let mut builder = gpui::PathBuilder::stroke(px(2.0));
                                            for (index, cell) in line.iter().enumerate() {
                                                let (x, y) = map(cell.0, cell.1);
                                                if index == 0 {
                                                    builder.move_to(point(px(x), px(y)));
                                                } else {
                                                    builder.line_to(point(px(x), px(y)));
                                                }
                                            }
                                            if let Ok(path) = builder.build() {
                                                window.paint_path(path, rgb(0xd04040));
                                            }
                                        }
                                        for rect in &caret_rects {
                                            let (x0, y0) = map(rect[0], rect[1]);
                                            let (x1, y1) = map(rect[2], rect[3]);
                                            let top = y0.min(y1);
                                            let height = (y1 - y0).abs().max(1.0);
                                            let x = (x0 + x1) / 2.0;
                                            window.paint_quad(quad(
                                                Bounds {
                                                    origin: point(px(x - 0.75), px(top)),
                                                    size: size(px(1.5), px(height)),
                                                },
                                                px(0.0),
                                                rgb(0xd04040),
                                                px(0.0),
                                                gpui::transparent_black(),
                                                Default::default(),
                                            ));
                                        }
                                    }

                                    let down = paint_entity.clone();
                                    window.on_mouse_event(
                                        move |event: &MouseDownEvent, _, window, cx| {
                                            if event.button != MouseButton::Left {
                                                return;
                                            }
                                            let local = (
                                                f32::from(event.position.x),
                                                f32::from(event.position.y),
                                            );
                                            window.activate_window();
                                            x11_focus::activate();
                                            down.update(cx, |view, cx| {
                                                if let Some(handle) = &view.focus_handle {
                                                    window.focus(handle);
                                                }
                                                let pt = view.to_points(
                                                    local,
                                                    (
                                                        f32::from(bounds.origin.x),
                                                        f32::from(bounds.origin.y),
                                                    ),
                                                );
                                                if view.mode == Mode::Select {
                                                    if let Some(index) = view.hit_widget(pt) {
                                                        view.start_edit(index, cx);
                                                        return;
                                                    }
                                                    if let Some(index) = view.hit_link(pt) {
                                                        view.follow_link(index, cx);
                                                        return;
                                                    }
                                                }
                                                view.begin_drag(pt);
                                                cx.notify();
                                            });
                                        },
                                    );
                                    let drag = paint_entity.clone();
                                    window.on_mouse_event(
                                        move |event: &MouseMoveEvent, _, _, cx| {
                                            if event.pressed_button != Some(MouseButton::Left) {
                                                return;
                                            }
                                            let local = (
                                                f32::from(event.position.x),
                                                f32::from(event.position.y),
                                            );
                                            drag.update(cx, |view, cx| {
                                                if view.selection.is_none() && view.draft.is_none()
                                                {
                                                    return;
                                                }
                                                let pt = view.to_points(
                                                    local,
                                                    (
                                                        f32::from(bounds.origin.x),
                                                        f32::from(bounds.origin.y),
                                                    ),
                                                );
                                                view.drag_to(pt);
                                                cx.notify();
                                            });
                                        },
                                    );
                                    let up = paint_entity.clone();
                                    window.on_mouse_event(move |_: &MouseUpEvent, _, _, cx| {
                                        up.update(cx, |view, cx| {
                                            view.end_drag();
                                            cx.notify();
                                        });
                                    });
                                },
                            )
                            .absolute()
                            .top_0()
                            .left_0()
                            .size_full(),
                        )
                        .children(stamp_overlays.into_iter().map(|(rect, text)| {
                            let mut top_left = tiny_skia::Point::from_xy(rect[0], rect[3]);
                            let mut bottom_right = tiny_skia::Point::from_xy(rect[2], rect[1]);
                            if let Some(transform) = transform {
                                transform.map_point(&mut top_left);
                                transform.map_point(&mut bottom_right);
                            }
                            let x = top_left.x.min(bottom_right.x);
                            let y = top_left.y.min(bottom_right.y);
                            let width = (bottom_right.x - top_left.x).abs().max(1.0);
                            let height = (bottom_right.y - top_left.y).abs().max(1.0);
                            div()
                                .flex()
                                .items_center()
                                .justify_center()
                                .absolute()
                                .left(px(x))
                                .top(px(y))
                                .w(px(width))
                                .h(px(height))
                                .overflow_hidden()
                                .border_1()
                                .border_color(rgb(0xd02020))
                                .text_color(rgb(0xd02020))
                                .text_size(px((height * 0.42).clamp(8.0, 28.0)))
                                .child(SharedString::from(text))
                        }))
                        .children(field_overlays.into_iter().map(
                            |(x, y, box_width, box_height, text, active, sibling)| {
                                let font = (box_height * 0.55).clamp(10.0, 22.0);
                                div()
                                    .flex()
                                    .items_center()
                                    .absolute()
                                    .left(px(x - 1.0))
                                    .top(px(y - 1.0))
                                    .w(px(box_width + 2.0))
                                    .h(px(box_height.max(16.0) + 2.0))
                                    .overflow_hidden()
                                    .bg(if active {
                                        rgb(0xfff3b0)
                                    } else if sibling {
                                        rgb(0xfff0d8)
                                    } else {
                                        rgb(0xffffff)
                                    })
                                    .text_color(rgb(0x000000))
                                    .text_size(px(font))
                                    .line_height(px(font * 1.12))
                                    .px_1()
                                    .border_1()
                                    .border_color(if active {
                                        rgb(0xff8c00)
                                    } else if sibling {
                                        rgb(0xffb060)
                                    } else {
                                        rgb(0xc8c8c8)
                                    })
                                    .child(SharedString::from(text))
                            },
                        )),
                )
        }
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap_3()
                .px_3()
                .py_1()
                .bg(rgb(0x2a2a30))
                .text_sm()
                .child(if let Some(hint) = editing_hint {
                    div().text_color(rgb(0xffd030)).child(hint)
                } else {
                    div().text_color(rgb(0x9aa0a6)).child(status_text)
                }),
        )
        .children(self.thumbs_open.then(|| {
            div()
                .absolute()
                .left_0()
                .top_0()
                .w(px(146.0))
                .h_full()
                .bg(rgb(0x232329))
                .border_1()
                .border_color(rgb(0x3d3d45))
                .flex()
                .flex_col()
                .children(self.thumbs_open.then(|| {
                    div()
                        .flex()
                        .flex_col()
                        .size_full()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .px_2()
                                .py_2()
                                .bg(rgb(0x2d2d34))
                                .text_sm()
                                .child(SharedString::from("Pages"))
                                .child(
                                    div()
                                        .id("thumbs-close")
                                        .px_2()
                                        .cursor_pointer()
                                        .child(SharedString::from("x"))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.thumbs_open = false;
                                            cx.notify();
                                        })),
                                ),
                        )
                        .child(
                            div()
                                .id("thumb-scroll")
                                .flex_1()
                                .overflow_scroll()
                                .px_1()
                                .py_1()
                                .children(thumb_rows),
                        )
                }))
        }))
        .children(self.sidebar_open.then(|| {
            div()
                .absolute()
                .left_0()
                .top_0()
                .w(px(260.0))
                .h_full()
                .bg(rgb(0x232329))
                .border_1()
                .border_color(rgb(0x3d3d45))
                .flex()
                .flex_col()
                .children(self.sidebar_open.then(|| {
                    div()
                        .flex()
                        .flex_col()
                        .size_full()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .px_2()
                                .py_2()
                                .bg(rgb(0x2d2d34))
                                .text_sm()
                                .child(SharedString::from("Contents"))
                                .child(
                                    div()
                                        .id("outline-close")
                                        .px_2()
                                        .cursor_pointer()
                                        .child(SharedString::from("x"))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.sidebar_open = false;
                                            cx.notify();
                                        })),
                                ),
                        )
                        .child(
                            div()
                                .id("outline-scroll")
                                .flex_1()
                                .overflow_scroll()
                                .px_2()
                                .py_1()
                                .children(outline_rows),
                        )
                }))
        }))
    }
}

fn main() {
    let mut args = std::env::args().skip(1);
    let mut path = None;
    let mut page = None;
    let mut selftest = false;
    let mut select = None;
    let mut dump_widgets = false;
    let mut dump_links = false;
    let mut snap = None;
    let mut find_query = None;
    let mut dump_outline = false;
    let mut thumb_page = None;
    let mut start_continuous = false;
    let mut image_page = None;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--selftest" => selftest = true,
            "--widgets" => dump_widgets = true,
            "--links" => dump_links = true,
            "--find" => find_query = args.next(),
            "--outline" => dump_outline = true,
            "--thumb" => thumb_page = args.next().and_then(|value| value.parse::<u32>().ok()),
            "--scroll" => start_continuous = true,
            "--image" => image_page = args.next().and_then(|value| value.parse::<u32>().ok()),
            "--snap" => {
                snap = args.next().and_then(|value| {
                    let parts = value
                        .split(',')
                        .filter_map(|part| part.trim().parse::<f32>().ok())
                        .collect::<Vec<_>>();
                    (parts.len() == 2).then(|| (parts[0], parts[1]))
                })
            }
            "--page" => page = args.next().and_then(|value| value.parse::<u32>().ok()),
            "--lines" => {
                select = Some([-1.0, -1.0, -1.0, -1.0]);
            }
            "--select" => {
                select = args.next().and_then(|value| {
                    let parts = value
                        .split(',')
                        .filter_map(|part| part.trim().parse::<f32>().ok())
                        .collect::<Vec<_>>();
                    (parts.len() == 4).then(|| [parts[0], parts[1], parts[2], parts[3]])
                })
            }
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
    if let Some(page) = image_page {
        let Some(info) = viewer.pages.iter().find(|info| info.index == page).cloned() else {
            eprintln!("torcular-gui: no page {page}");
            std::process::exit(1);
        };
        match render_page_image(&viewer.document, &info, viewer.dpi) {
            Ok(raster) => println!("image page {page}: {}x{}", raster.width, raster.height),
            Err(error) => {
                eprintln!("torcular-gui: {error}");
                std::process::exit(1);
            }
        }
        return;
    }
    if let Some(page) = thumb_page {
        let Some(info) = viewer.pages.iter().find(|info| info.index == page).cloned() else {
            eprintln!("torcular-gui: no page {page}");
            std::process::exit(1);
        };
        match render_raster(&viewer.document, &info, 24.0) {
            Ok(raster) => println!("thumb page {page}: {}x{}", raster.width, raster.height),
            Err(error) => {
                eprintln!("torcular-gui: {error}");
                std::process::exit(1);
            }
        }
        return;
    }
    if dump_outline {
        for (index, row) in viewer.outline.iter().enumerate() {
            println!(
                "{index}: {}{} -> {:?}",
                "  ".repeat(row.depth),
                row.title,
                row.page
            );
        }
        return;
    }
    if let Some(query) = find_query {
        let raster = match render_raster(&viewer.document, &viewer.pages[viewer.page], viewer.dpi) {
            Ok(raster) => raster,
            Err(error) => {
                eprintln!("torcular-gui: {error}");
                std::process::exit(1);
            }
        };
        viewer.set_raster(raster);
        let matches = viewer.find_matches_in(&query);
        println!("{} match(es) for {query:?}", matches.len());
        for rect in &matches {
            println!(
                "[{:.1},{:.1},{:.1},{:.1}]",
                rect[0], rect[1], rect[2], rect[3]
            );
        }
        return;
    }
    if let Some(point) = snap {
        let raster = match render_raster(&viewer.document, &viewer.pages[viewer.page], viewer.dpi) {
            Ok(raster) => raster,
            Err(error) => {
                eprintln!("torcular-gui: {error}");
                std::process::exit(1);
            }
        };
        let snapped = snap_caret_x(&raster.lines, point);
        println!("snap {point:?} -> x {snapped:.3}");
        return;
    }
    if dump_links {
        let raster = match render_raster(&viewer.document, &viewer.pages[viewer.page], viewer.dpi) {
            Ok(raster) => raster,
            Err(error) => {
                eprintln!("torcular-gui: {error}");
                std::process::exit(1);
            }
        };
        for (index, link) in raster.links.iter().enumerate() {
            let mut top = tiny_skia::Point::from_xy(link.rect[0], link.rect[3]);
            let mut bottom = tiny_skia::Point::from_xy(link.rect[2], link.rect[1]);
            raster.transform.map_point(&mut top);
            raster.transform.map_point(&mut bottom);
            println!(
                "{index}: pt=[{:.1},{:.1},{:.1},{:.1}] px=[{:.1},{:.1}] {:.1}x{:.1} target={:?}",
                link.rect[0],
                link.rect[1],
                link.rect[2],
                link.rect[3],
                top.x.min(bottom.x),
                top.y.min(bottom.y),
                (bottom.x - top.x).abs(),
                (bottom.y - top.y).abs(),
                link.target
            );
        }
        return;
    }
    if dump_widgets {
        let raster = match render_raster(&viewer.document, &viewer.pages[viewer.page], viewer.dpi) {
            Ok(raster) => raster,
            Err(error) => {
                eprintln!("torcular-gui: {error}");
                std::process::exit(1);
            }
        };
        for (index, widget) in raster.widgets.iter().enumerate() {
            let mut top = tiny_skia::Point::from_xy(widget.rect[0], widget.rect[3]);
            let mut bottom = tiny_skia::Point::from_xy(widget.rect[2], widget.rect[1]);
            raster.transform.map_point(&mut top);
            raster.transform.map_point(&mut bottom);
            println!(
                "{index}: name={:?} pt=[{:.1},{:.1},{:.1},{:.1}] px=[{:.1},{:.1}] {:.1}x{:.1} value={:?}",
                widget.name,
                widget.rect[0],
                widget.rect[1],
                widget.rect[2],
                widget.rect[3],
                top.x.min(bottom.x),
                top.y.min(bottom.y),
                (bottom.x - top.x).abs(),
                (bottom.y - top.y).abs(),
                widget.value
            );
        }
        return;
    }
    if let Some(rect) = select {
        if rect == [-1.0, -1.0, -1.0, -1.0] {
            let raster =
                match render_raster(&viewer.document, &viewer.pages[viewer.page], viewer.dpi) {
                    Ok(raster) => raster,
                    Err(error) => {
                        eprintln!("torcular-gui: {error}");
                        std::process::exit(1);
                    }
                };
            for line in &raster.lines {
                println!(
                    "{:.3} {:.3} {:.3} {:.3}\t{}",
                    line.bbox[0], line.bbox[1], line.bbox[2], line.bbox[3], line.text
                );
            }
            return;
        }
        let raster = match render_raster(&viewer.document, &viewer.pages[viewer.page], viewer.dpi) {
            Ok(raster) => raster,
            Err(error) => {
                eprintln!("torcular-gui: {error}");
                std::process::exit(1);
            }
        };
        let (text, count) = select_text(&raster.lines, rect);
        println!("{count} line(s):");
        println!("{text}");
        return;
    }
    if selftest {
        let raster = render_raster(&viewer.document, &viewer.pages[viewer.page], viewer.dpi)
            .map_err(|error| {
                eprintln!("torcular-gui: {error}");
                std::process::exit(1);
            })
            .unwrap();
        println!(
            "torcular-gui selftest: page {}/{} {}x{} {} glyph(s) {} widget(s)",
            viewer.page + 1,
            viewer.pages.len(),
            raster.width,
            raster.height,
            raster.lines.len(),
            raster.widgets.len()
        );
        return;
    }
    if start_continuous {
        viewer.continuous = true;
        viewer.refresh_page_metrics();
    }
    let initial = render_raster(&viewer.document, &viewer.pages[viewer.page], viewer.dpi);
    match initial {
        Ok(raster) => viewer.set_raster(raster),
        Err(error) => viewer.error = Some(error),
    }
    Application::new().run(move |cx: &mut App| {
        let bounds = Bounds::centered(None, size(px(1100.0), px(1000.0)), cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                focus: true,
                show: true,
                ..Default::default()
            },
            |window, cx| {
                let handle = cx.focus_handle();
                viewer.focus_handle = Some(handle.clone());
                let view = cx.new(|_| viewer);
                window.activate_window();
                window.focus(&handle);
                x11_focus::activate_when_mapped();
                view
            },
        )
        .expect("open window");
        cx.activate(true);
    });
}
