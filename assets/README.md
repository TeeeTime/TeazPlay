# App icon

| File | Purpose |
|---|---|
| `app-icon.svg` | **Master icon.** All app icons are generated from it. |
| `app-icon-original.png` | The original 1024×1024 raster artwork the SVG was vectorized from. |

The SVG reproduces the original closely: the rounded square (corner radius 185), the background
gradient (two layered linear gradients fitted to the artwork), the topographic lines (traced
from the PNG) and the cast symbol (rebuilt geometrically).

Regenerate the app icons after changing the SVG:

```sh
npx tauri icon assets/app-icon.svg -o src-tauri/icons
```

Then delete the generated folders/files the Windows build doesn't use (`android/`, `ios/`,
`icon.icns`, `Square*.png`, `StoreLogo.png`, `64x64.png`).

# Installer images

`pattern.jpg` is the source for the NSIS installer images in `src-tauri/windows/`:

| File | Size | Shown on |
|---|---|---|
| `installer-sidebar.bmp` | 164×314 | Welcome and finish pages (center slice of the pattern) |
| `installer-header.bmp` | 150×57 | Header of all other installer and uninstaller pages (strip from the upper part) |

Both must be 24-bit BMPs at exactly these sizes.
