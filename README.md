# Vertika

A fast, native webtoon and manga reader for Windows.

![Library](docs/screenshots/library.jpg)

| Browse a source | Series page | Reader |
| --- | --- | --- |
| ![Browse](docs/screenshots/browse.jpg) | ![Series page](docs/screenshots/series.jpg) | ![Reader](docs/screenshots/reader.jpg) |

## Features

- **Seamless vertical reader.** Each chapter is one continuous strip, with no
  seams or gaps between images, just like reading on the website. It scrolls
  smoothly and runs straight on into the next chapter.
- **Local library.** Reads folders of images and CBZ/ZIP, CBR/RAR and CB7/7z
  files, with covers, categories, reading history and exact resume.
- **Online sources.** Browse, search and follow series from Asura Scans,
  Drake Scans, Flame Comics, Kodoku Studio, ManhuaPlus, QiScans, StoneScape, TCB Scans,
  Thunder Scans, Vortex Scans and Webtoons. New chapters are checked for in
  the background.
- **Downloads.** Keep chapters for offline reading, as folders of images or
  as CBZ files other comic readers open too.
- **Backups and updates.** Daily library backups, and Vertika updates itself
  from this repository's releases.

## Install

Download the newest **Vertika-x.y.z-setup.exe** (or the portable zip) from
[Releases](https://github.com/Staff-Member/Vertika/releases).

- The **setup** installs for your user only (no administrator prompt), and
  can add "Open with Vertika" for .cbz, .cbr and .cb7 files.
- The **portable zip** runs from any folder and keeps its data next to it.

The files aren't code-signed, so Windows SmartScreen may warn the first
time: choose **More info → Run anyway**. Vertika needs a CPU with AVX2
(roughly 2013 or newer).

## Using it

- **Add a folder** of your comics from the menu, or drop a folder or archive
  on the window. Online series are added from **Browse**.
- **Ctrl+K** opens the command palette: every command, screen and series.
- While reading: **↓ / ↑**, **Space** and the mouse wheel scroll; **N / P**
  go to the next or previous chapter; **Ctrl + / −** change the page width
  (remembered per series); **F** is fullscreen; **Esc** goes back.
- All keys can be changed under **Settings → Keyboard**.

## Building

```
cargo build --release
cargo test
```

The Windows release can also be cross-compiled from Linux with
`cargo build --release --target x86_64-pc-windows-gnu` (needs mingw-w64 and
NASM). `tools/package.sh` builds the installer and portable zip.

To release, raise `version` in `Cargo.toml`, merge to `main` and run
**Actions → Release**.

## License

[MIT](LICENSE)
