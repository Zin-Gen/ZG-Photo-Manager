# ZG Photo Manager

A fast picture viewer and manager for Windows, written in Rust. Free software, no telemetry, no network access.

## Download

[ZG Photo Manager 0.9.4 for Windows (64-bit)](https://github.com/Zin-Gen/ZG-Photo-Manager/raw/main/download/ZG-Photo-Manager-0.9.4-windows.zip)
(5.0 MB): unpack the zip anywhere and start `ZG Photo Manager.exe`. There is no installer.

## What it does

- **View**: one picture at a time, zoom, animations, EXIF and file information, embedded ICC profiles converted to sRGB
- **Manage**: folder tree with thumbnails, details, tiles or a filmstrip; moving, copying and deleting files
- **Batch**: renaming and converting many files at once, with previews and undo for renaming
- **Duplicates**: finds copies of pictures in other sizes, formats or qualities and compares them side by side

**Reads:** JPEG, PNG and APNG, BMP, GIF, TIFF, WebP (also animated), AVIF (still pictures), TGA, DDS, PSD/PSB,
and the embedded previews of Affinity files.
**Writes:** JPG, PNG, GIF, BMP, TGA, DDS.

Keys and a detailed description of every mode are in [README.txt](README.txt).

## What it uses

| Component | What for | License |
|---|---|---|
| [Rust](https://www.rust-lang.org/) (edition 2021) | language and standard library | MIT or Apache-2.0 |
| [egui / eframe](https://github.com/emilk/egui) 0.37 | window and user interface, drawn with OpenGL (`glow`) | MIT or Apache-2.0 |
| [windows-sys](https://github.com/microsoft/windows-rs) 0.61 | calls to the Windows API | MIT or Apache-2.0 |
| Ubuntu Light, Hack, Noto Emoji and other egui default fonts | text and symbols | see [THIRD-PARTY.md](THIRD-PARTY.md) |
| OpenCL (optional, from the graphics driver) | faster duplicate search | not included |
| [bcdec_rs](https://crates.io/crates/bcdec_rs) 0.2 | reference BC7 decoder, tests only | MIT |

These libraries bring further crates with them. The full list with versions and licenses is in
[THIRD-PARTY.md](THIRD-PARTY.md).

**Own code:** all picture decoders (including AV1 for AVIF), all encoders, color management, resampling, the
thumbnail cache, batch processing and the duplicate search. Some decoders use constant tables from the format
specifications and libwebp, also listed in THIRD-PARTY.md.

## Building

You need [Rust](https://rustup.rs/) and the MinGW-w64 linker. On Ubuntu or Debian:

```sh
sudo apt install gcc-mingw-w64-x86-64
rustup target add x86_64-pc-windows-gnu
cargo build --release --target x86_64-pc-windows-gnu
cp target/x86_64-pc-windows-gnu/release/zgphotomanager.exe "ZG Photo Manager.exe"
```

The program is released as `ZG Photo Manager.exe`. Cargo does not allow spaces in a program name, hence the copy
at the end. The settings stay in `zgphotomanager.ini`, whatever the exe is called.

Tests: `cargo test --release`. The test `attack_files` needs damaged sample files that are not in this repository,
so it fails without them; skip it with `cargo test --release -- --skip attack_files`.

## License

[GNU General Public License](LICENSE), version 3 or later.
Third-party components keep their own licenses, see [THIRD-PARTY.md](THIRD-PARTY.md).
