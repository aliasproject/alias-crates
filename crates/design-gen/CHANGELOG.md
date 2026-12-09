# Changelog

All notable changes to `design-gen`. Versions follow semver; each is tagged `design-gen-v<version>`.

## 2.3.0 (unreleased)

- Moved into alias-crates as one library and binary, from the copies in each app's `design/` folder. Apps call `design_gen::main(root)` from a small wrapper and depend on a tag (README, "Use in an app").
- Based on 2.1.0. Every app's output on 2.0.0, 2.1.0 or 2.2.0 is unchanged apart from the header's version, except 2.2.0's CSS (below).
- Names no app and is MIT-licensed.
- Open before release: 2.2.0's CSS output (`"only": "css"`, other themes under `:root[data-theme="<id>"]`, type styles as `--<group>-<style>` in px), which one app uses, isn't in this version yet.

## 2.2.0

- CSS custom properties for web pages, separately from 2.1.0's: the first theme on `:root`, any other on `:root[data-theme="<id>"]`; type styles as `--<group>-<style>` in px; `"only": "css"` (2.1.0 calls it `"web"`).

## 2.1.0

- CSS custom properties for a website (`outputs.css`: `path`, `selector`, `note`, and `appearance` with two themes); type sizes in rem, line height and letter spacing; a font family's `css` fallback; `"only": "web"`; `only` on a type group.

## 2.0.0

- The generator as copied into each app.
