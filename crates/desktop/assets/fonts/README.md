# Brand fonts

The Oz brand book's three faces, bundled so the app never asks the system for
a font by name. All three are under the SIL Open Font License 1.1; each
license is in `licenses/`. None declares a Reserved Font Name.

| Face | Use | Files | Source |
|---|---|---|---|
| Bricolage Grotesque | Display and headings | SemiBold, Bold | [google/fonts `ofl/bricolagegrotesque`](https://github.com/google/fonts/tree/ba5b6e57f9ba58c967fbe54dafb5eaa12fcc77c9/ofl/bricolagegrotesque) |
| Gabarito | UI text | Regular, Medium, SemiBold | [google/fonts `ofl/gabarito`](https://github.com/google/fonts/tree/ba5b6e57f9ba58c967fbe54dafb5eaa12fcc77c9/ofl/gabarito) |
| JetBrains Mono | Times and numbers | Regular, Medium | [JetBrains/JetBrainsMono `fonts/ttf`](https://github.com/JetBrains/JetBrainsMono/tree/19371302b95d218af43299bce79ddbddd0bc364d/fonts/ttf) |

GPUI picks a face by family and weight and does not set variation axes, so
Bricolage Grotesque and Gabarito ship as static instances cut from their
variable fonts. Bricolage Grotesque is cut at `opsz=24`, `wdth=100`, which
suits heading sizes in the window. To cut them again with fontTools:

```sh
# bricolage.ttf, gabarito.ttf and jbm-{Regular,Medium}.ttf downloaded into SRC
python3 instance.py SRC crates/desktop/assets/fonts
```
