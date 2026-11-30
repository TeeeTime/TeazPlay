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
