# slopman

A small, fast HTTP client for macOS, in the spirit of Insomnia and Postman, without the testing and team features. Built with Rust and [GPUI](https://gpui.rs) (the UI framework behind Zed). Everything is stored locally in SQLite.

![slopman](docs/screenshot.png)

## Features

- Requests with method, URL, query params, headers, body (JSON with format and validation, text, form, multipart with file uploads, or a raw file) and auth (Bearer, Basic, API key)
- Cancel a running request, and pick the request timeout (10 seconds to 5 minutes) from the ⋯ menu
- Nested folders with their own variables, default headers and auth; everything inside inherits them
- `{{variables}}` everywhere, with autocomplete (type `{{`, Tab or Enter to accept), colored pills (red when undefined), the value on hover, and click a pill to change its value right there (it is saved in the folder that defines it, or added to the nearest folder). Built-ins: `{{$uuid}}`, `{{$timestamp}}`, `{{$isoTimestamp}}`, `{{$randomInt}}`
- Responses with status, time, size, highlighted and searchable JSON, raw view and headers; the last response of each request is kept
- Import from cURL (including `-F`, `--data-binary @file` and `-T`) or from OpenAPI 3 / Swagger 2 files (JSON or YAML); copy any request as cURL
- Preview tabs like in code editors: a single click opens an italic tab that the next click replaces; double-click, edit or send to keep it
- Tabs (drag to reorder, right-click to close others), quick open (⌘P), drag and drop in the sidebar
- Autosave, restores your open tabs, idles at 0% CPU and about 70 MB of RAM

## Install

Requires macOS 12+ and a [Rust toolchain](https://rustup.rs) (stable, edition 2024). Xcode is not needed; the Command Line Tools are enough.

```sh
git clone https://github.com/AVMG20/slopman.git
cd slopman
./bundle.sh --install
```

This builds a release binary, wraps it in `Slopman.app` and copies it to `/Applications`. Without `--install` the app is left in `target/Slopman.app`.

## Build and run from source

```sh
cargo run --release   # run the app
cargo test --workspace  # run the tests
```

Data lives in `~/Library/Application Support/slopman/slopman.db`.

## Keyboard shortcuts

| Keys | Action |
|---|---|
| ⌘↵ | Send request |
| ⌘N / ⇧⌘N | New request / new folder |
| ⌘P | Quick open |
| ⌘W | Close tab (shift-click or middle-click a tab also closes it) |
| ⌃Tab, ⌘1–9 | Switch tabs |
| ⌘B | Toggle sidebar |
| F2 / ⌘D | Rename / duplicate the selected item |
| ⇧⌘I / ⇧⌘O | Import cURL / import OpenAPI |
| ↑ ↓ ← → ↵ ⌘⌫ | Navigate, open and delete in the sidebar |

## Project layout

- `crates/core`: data model, SQLite storage, `{{variable}}` resolution, HTTP (ureq), cURL and OpenAPI import
- `src`: the GPUI app (sidebar, tabs, request and response views)
