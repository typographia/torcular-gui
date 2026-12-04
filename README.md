# torcular-gui

A minimal GPUI desktop shell (Zed UI framework) over the reader: it renders
the requested page with the same interpreter/renderer as the CLI and shows it
in a native window.

```sh
cargo run -p torcular-gui -- <pdf> [--page N]
cargo run -p torcular-gui -- <pdf> --selftest   # render without a window
```

Build requirements: GPUI 0.2 with the wayland feature, plus the system
libraries it links (`libxkbcommon`, `libxkbcommon-x11`, freetype).  On a
system that ships only `libxkbcommon-x11.so.0` the dev symlink is missing;
point the linker at it, for example:

```sh
mkdir -p /tmp/xkblib
ln -sf /usr/lib/x86_64-linux-gnu/libxkbcommon-x11.so.0 /tmp/xkblib/libxkbcommon-x11.so
LIBRARY_PATH=/tmp/xkblib cargo build -p torcular-gui
```

## Using the shell

- Prev / Next page, `-` / `+` zoom (25% steps, re-rasterised on the background
  executor).  The last three page/dpi rasters are cached, so paging back (or
  PgUp/PgDn/Home/End) re-applies the bitmap immediately; changing pages
  commits an open field edit first.
- Select: drag across text to highlight glyph boxes, Copy puts the text on the
  clipboard.  The anchor and cursor snap to the nearest glyph edge in the line
  under the pointer, so a drag starts and ends on whole characters.
- Ink: drag to draw; strokes are written as Ink annotations on Save.
- Highlight: select text, press Highlight, and Save writes a /Highlight
  annotation (/QuadPoints per line, Multiply appearance) over the selection.
- Links: clicking a /Link annotation jumps to its internal page or opens the
  URI with the platform handler; unsupported targets are reported in the
  status bar.
- Scroll/Paged toggles a continuous view: every page is stacked vertically and
  only the pages in the viewport (+-1) are rasterised, at the current zoom, on
  the background executor.  Images are cached and pages three or more away are
  dropped, so memory stays near a handful of pages.  Clicking a page focuses it
  (blue border) and it carries the full interaction layer: selection, ink,
  form fields, link hits, find and highlight overlays all work on the focused
  page.  Other pages are plain bitmaps until clicked.
- Open (or Ctrl+O) asks the system file chooser (xdg-desktop-portal) and loads
  the picked PDF into the same window; the previous document's annotations,
  form values and caches are dropped while the window keeps its focus.
- Pages opens a thumbnail strip: page bitmaps are rendered in the background
  at 24 dpi for the current page +-8 (pages further away keep a numbered
  placeholder) and clicking one jumps to that page.  It and Contents share the
  left side, so opening one closes the other.
- Contents opens a sidebar with the document outline (titles, nesting and
  page targets from /Outlines); clicking an entry jumps to its page.  The x
  in the sidebar header or the Contents button closes it.
- Find: Ctrl+F opens a find bar.  Typing matches the loaded page
  case-insensitively, Enter cycles through the hits and, when the page has
  none, keeps searching page by page until the document ends; Esc closes.
  Matches are drawn yellow with the active hit in orange.
- Caret mode places a /Caret mark at the click (drawn as a thin red bar);
  Stamp mode places a DRAFT /Stamp whose appearance is a bordered Helvetica
  label.  Both are saved with the document and undone with Ctrl+Z.
- Forms: click a text field and type.  The field shows a yellow overlay with
  the live value while it is being edited; Enter commits and saves.  Clearing
  the text (Backspace over the whole value) and committing removes /V from the
  field instead of keeping the old value.
- Keyboard: Enter commits (and saves), Esc cancels, Tab commits and moves to
  the next field, PageUp/PageDown page, Ctrl+S saves, Ctrl+C copies the
  selection, Ctrl+Z undoes the last field commit or ink stroke.
- Boxes that belong to the same AcroForm field are highlighted together while
  editing and the status bar shows `box 1/2`.  PDF keeps one /V per field,
  so every widget of that field shows the same value after a commit.
- Save (or Enter) writes the edited document to
  `$XDG_DATA_HOME/torcular/edits/<filename>.edited.pdf` (default
  `~/.local/share/...`); the status bar prints the path.

## Backends and input

gpui is built with both `x11` and `wayland`; when `WAYLAND_DISPLAY` is set the
Wayland backend is used, which is what a GNOME Wayland session needs.  Under
X11 the shell re-sends `_NET_ACTIVE_WINDOW` with a real server timestamp:
mutter rejects the `CurrentTime` request that gpui emits, so the window never
receives keyboard focus and typed characters are dropped.

Keyboard listeners must be registered on the element that owns the focus
handle (`div().track_focus(handle).on_key_down(...)`); `window.on_key_event`
attaches to the node that is being painted, which is not on the focus dispatch
path.
