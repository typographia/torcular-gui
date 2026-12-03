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

The app renders one page per invocation; paging, zoom and text selection are
the next GPUI steps.
