# design-gen

Builds an app's theme code from its design tokens, and checks it. Every app keeps its design values in one file, `design/tokens.json` (the Design System artifact's format: lists of `{name, value, usage}`, with colours per theme), and design-gen writes each platform's code from it:

- **Rust:** colour constants per theme, the font families, and the type scale, spacing, radii, sizes, shadows, motion, multiples and tables.
- **Swift:** a SwiftUI enum of the colours, or UIKit and AppKit colours that follow dark and light mode.
- **CSS:** custom properties for a web page.

`design/build --check` fails when a generated file is out of date, or when a text and background pair listed in the tokens misses its WCAG 2.2 AA minimum.

It has no dependencies, so any repo with a Rust toolchain runs it with nothing else to install.

## Use in an app

An app's `design/` folder holds `tokens.json`, the `build` script, and a small wrapper crate that depends on design-gen by tag.

`design/Cargo.toml`:

```toml
# design/build runs this. It's its own workspace, apart from the app's.
[package]
name = "design-build"
version = "0.0.0"
edition = "2024"
publish = false

[dependencies]
design-gen = { git = "https://github.com/aliasproject/alias-crates", tag = "design-gen-v2.3.0" }

[workspace]
```

`design/src/main.rs`:

```rust
fn main() -> std::process::ExitCode {
    // The repo root: the folder above design/.
    design_gen::main(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap())
}
```

`design/build`:

```sh
#!/bin/sh
# Builds the themes from design/tokens.json.
#
#   design/build          write the generated files
#   design/build --check  exit 1 if a generated file is out of date, or a
#                         contrast pair misses its minimum
set -eu
here=$(cd "$(dirname "$0")" && pwd)
exec cargo run --quiet --locked \
    --manifest-path "$here/Cargo.toml" \
    --target-dir "$here/../target/design-build" \
    -- "$@"
```

Commit `design/Cargo.lock` too, so the tag's commit is pinned. To move to a new version, change the tag, run `cargo update --manifest-path design/Cargo.toml -p design-gen`, then `design/build`, and commit the regenerated files: their header names the new version.

To try a change to design-gen on an app before it's tagged, run the binary from the app's root: `cargo run --manifest-path ../alias-crates/Cargo.toml -p design-gen -- --check`.

## Changing a value

1. Edit `tokens.json`. Every token needs a `usage` note. Names are lowercase words joined by hyphens, and unique across all families except type styles, which are unique within their group and, in the CSS, across groups (`key-held` becomes `--key-held`; the `result` style becomes `--result-size`, `--result-weight` and `--result-line-height`). Units:
   - colours: a lowercase `#rrggbb` per theme, and an optional `alpha` (above 0, at most 1);
   - spacing, radius, size and type sizes: px (`"16px"`). The CSS writes type sizes in rem (px ÷ 16), so a web page's text follows the reader's font size; the other lengths stay px;
   - type styles: `fontSize`, an optional `fontWeight` (100 to 900), and for the CSS an optional `lineHeight` (a multiple of the size, `1.25`, or px) and `letterSpacing` (`"-0.02em"`, px, or `"0"`);
   - motion: whole milliseconds (`"200ms"`, `"1.5s"`) or `"cubic-bezier(x1, y1, x2, y2)"`;
   - scale: a plain number above 0 (`1.3`).
2. Run `design/build` from anywhere in the repo. It needs only Cargo.
3. Commit `tokens.json` and the generated files together.

In code, use the generated constants (or, on the web, the custom properties: `var(--accent)`) instead of a literal value.

## The check

`design/build --check` changes nothing. Any other argument is a usage error (exit 2), so a typo never writes files. It exits 1 when:

- a generated file differs from what `tokens.json` produces (edited by hand, or the build wasn't run), or
- a pair in `contrast` falls below its `min`: 4.5 for text; 3 for large text, icons, control borders and focus rings. It uses the WCAG 2.2 relative-luminance formula and prints every pair with its ratio. `fgAlpha` blends the foreground over the background first, and a colour's own `alpha` multiplies the pair's. A translucent background (`bgAlpha`, or a colour with an alpha) names what's under it in `bgOver`: one colour, or a stack of layers, bottom first, each a colour or `{"color", "alpha"}` with the bottom one opaque. With two themes, a pair without `theme` is checked in each.

Decorative lines (1 px dividers) aren't controls, so they aren't in the list.

A pair with a `pending` note is a known miss waiting on a design decision. It also needs `theme` (with more than one theme), `ticket` (the ticket that fixes it, `ALI-…`) and `was` (the ratio it fails at when marked). The check prints it with its note and doesn't fail on it. It does fail if the pair gets worse than `was` (at two decimals), and once the pair passes, so the note can't outlive the fix. Remove all three keys when the fix lands.

Each app's CI runs `design/build --check`. The generator builds into the app's `target/design-build`, apart from the app's builds.

## The generator

**design-gen 2.3.0.** That's the `version` in this crate's `Cargo.toml`; `design/build --help` prints it, and every generated file's header names it.

The generator has nothing app-specific: the outputs, their paths and every value come from `tokens.json`. It has no dependencies, and each app's `design/` wrapper is its own Cargo workspace, so it builds the same inside any repo. What it reads, in full:

- `outputs`: at least one of `rust`, `swift` and `css`.
- `outputs.rust.path`: where the Rust module goes. Add `mod tokens;` (or whatever the file is called) and build the theme from its constants.
- `outputs.swift`: optional (`path`, `enum`, `note`, and `enums` to rename `type`, `spacing`, `radius`, `size`, `shadow`, `motion` or `scale`). With one theme, colours are SwiftUI `Color`s. With `colorType` (the app's typealias for UIColor/NSColor) and `appearance` (`{"dark": "<theme>", "light": "<theme>"}`), they're UIKit/AppKit colours that follow the appearance, through a helper named `dynamic` (so no colour can take that Swift name); an app with more than one theme needs these.
- `outputs.css` (since 2.1.0): optional (`path`, `selector`, default `:root`, and `note`, written as a comment under the header). Each token written to CSS is a custom property named `--<token-name>`, under a comment with its usage note:
  - colours: `#rrggbb`, or `rgb(r g b / a)` for a colour with an alpha;
  - font families: `--font-<name>`, the quoted family and then the family's `css` fallback, if it has one;
  - type styles: for every style in every group written to CSS, `--<style>-size` in rem (px ÷ 16, trimmed: 56px is `3.5rem`), `--<style>-weight`, and `--<style>-line-height` (a multiple as written, px in rem) and `--<style>-letter-spacing` when the style gives them. Style names must be unique across the groups written to CSS, and no property may meet another token's (`--key-size` from a `key` style and a `key-size` token is an error);
  - spacing, radius and size: px; motion: `ms`, or the `cubic-bezier(...)`; scale: the plain number;
  - shadows: `Xpx Ypx Blurpx`, the spread in px if given, then `rgb(0 0 0 / opacity)`, or `var(--<colour>)` for a shadow drawn in a colour token, which must then be written to CSS too.

  With more than one theme, `outputs.css` needs `appearance` (`{"dark": "<theme>", "light": "<theme>"}`, as Swift's): the dark theme's colours go under the selector, and the light theme's, where they differ, in `@media (prefers-color-scheme: light)`. `selector` and a family's `css` can't hold braces, semicolons, backslashes, comment markers or unpaired quotes.
- Any family can be left out; an empty one isn't written. `type.families[].rust` names a font family's constant (default `FONT_<NAME>`); `type.families[].css` (since 2.1.0) is its CSS fallback list (`"ui-monospace, monospace"`).
- `"only": "rust"`, `"swift"` or `"web"` on a colour, another family's token or (since 2.1.0) a type group writes it for that output alone: `"web"` is the CSS output. A token without `only` goes to every output. A group with a `swift` name is written to Swift, so it can't be `only` another output. `lineHeight` and `letterSpacing` are written to the CSS only.
- A colour's `alpha`: one number (above 0, up to 1) for every theme, or an object with one per theme (`{"light": 0.12, "dark": 0.18}`; `1` where it's opaque in that theme). Rust writes `<NAME>_ALPHA` beside the colour in every theme, Swift an `.opacity()` (or the UIKit/AppKit colour's alpha), CSS an `rgb(r g b / a)`, and the contrast check composites it, multiplied by the pair's own alpha. A pair whose background (`bg`) is a translucent colour needs `bgOver`; a translucent foreground doesn't.
- `shadow`: `{"x", "y", "blur"}` in px, an optional `spread` in px (which may be negative), and either an `opacity` for the black or a `color` naming a colour token, drawn at that colour's own alpha (its `opacity` in Rust is then 1). SwiftUI shadows take neither a spread nor a colour, so with a Swift output such a shadow needs `"only": "rust"` or `"web"`.
- `scale`: unitless multiples, a number above 0 (`1.75`).
- `tables`: a list of an app's own families that the others can't express, each `{"name", "usage", "columns", "rows"}`. `columns` is a list of `{"name", "type", "usage"}`; `rows` is a list of `{"name", "value", "usage"}`, with `value` an object of column name to cell. Column types:
  - `color`: a colour token's name, written as that token's constant, so the contrast list checks the same value. It needs exactly one theme, and the colour must be opaque (no `alpha`; put an alpha in a `number` column) and written to Rust.
  - `time`: `"HH:MM"`, 00:00 to 23:59, written as minutes since midnight (`u16`).
  - `px`: `"16px"`, as `f32`.
  - `number`: any number, as `f32`.
  - `text`: a string without quotes, backslashes or control characters, as `&'static str`.

  A table is written to Rust only (it needs `outputs.rust`), as a module named after it with a `Row` struct (`name`, then a field per column), one constant per row and `ALL` in the file's order, each laid out as rustfmt lays it out, so `cargo fmt --check` passes on the generated file. Table names share the token names' space; rows and columns are unique within their table. A contrast pair's `fgAlpha` or `bgAlpha` can name a `number` cell as `"table.row.column"`.
- Numbers must fit an `f32` (`1e39px` is an error). Durations are whole milliseconds, written as digits with an optional decimal point (`"260ms"`, `"1.001s"`) and read exactly, not as floating point: any fraction of a millisecond is an error, however small (`"0.5ms"`, `"0.0000001ms"`) and however large the value.
- `tokens.json` is UTF-8 without a byte order mark; the build says so if it has one.

The check prints each ratio rounded to two decimals, except that a ratio just under its pair's `min` is cut instead (4.499:1 prints as 4.49, not 4.50). The printed number is the one compared with `min`, so a pair never passes by rounding up, as WCAG has it, and pending pairs compare the shown ratio with `was`: a pair at 2.996:1 with `min` 3 shows 2.99, so its `was` is 2.99.


## Changing the generator

1. Change it here, with tests, and raise the version in `Cargo.toml`: a patch for a fix, a minor version for a new feature, a major one for a change to the token syntax or to an existing app's generated files. Add the change to `CHANGELOG.md`.
2. Run the new version on every app's `tokens.json` (the binary above, from each app's root) and list in the PR what changes in each app's generated files, apart from the header.
3. After the merge, tag it (`design-gen-v<version>`), then move each app to the tag, one PR per app.
