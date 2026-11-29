# Assets

Drop an optional TrueType font at `/etc/orb-watch/font.ttf` on the watch (for example **Inter** or **JetBrains Mono**) to enable crisp `fontdue` anti-aliased typography.

If no TTF file is present, `orb-watch` automatically falls back to its built-in minimal vector/bitmap renderer so the binary compiles and boots cleanly with zero external assets.
