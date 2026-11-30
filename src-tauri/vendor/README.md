# Vendored third-party code

| Path | Origin | License |
|---|---|---|
| `playfair/` | [UxPlay](https://github.com/FDH2/UxPlay) `lib/playfair` @ `dcbeb072d537521037d9a3f99e9ce00cf0a93b71` (originally by EstebanKubata) | GPL-3.0 (see `playfair/LICENSE.md`) |
| `fairplay_replies.rs` | Byte tables extracted from UxPlay `lib/fairplay_playfair.c` @ same commit | LGPL-2.1-or-later |

The playfair sources are compiled unmodified by `build.rs` via the `cc` crate.
