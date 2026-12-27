<div align="center">
  <img src="assets/newton.svg" width="80" height="80" alt="">
  <h1>Newton</h1>
  <p>A local, native UI design tool with built-in MCP.</p>
  <p>
    <a href="https://github.com/toasty-dev/Newton/releases/latest"><img src="https://img.shields.io/github/v/release/toasty-dev/Newton?color=3884ff" alt="Latest Newton release"></a>
    <a href="https://github.com/toasty-dev/Newton/actions/workflows/build.yml"><img src="https://img.shields.io/github/actions/workflow/status/toasty-dev/Newton/build.yml?branch=main&amp;label=build" alt="Build status"></a>
    <a href="https://www.rust-lang.org/"><img src="https://img.shields.io/badge/language-Rust-9e3921?logo=rust" alt="Written in Rust"></a>
    <img src="https://img.shields.io/badge/platform-Linux%20%7C%20Windows%20%7C%20macOS-4c566a" alt="Runs on Linux, Windows and macOS">
    <a href="LICENSE"><img src="https://img.shields.io/github/license/toasty-dev/Newton?color=7c5cff" alt="MIT license"></a>
  </p>
  <p><a href="#showcase">Showcase</a> · <a href="#install">Install</a> · <a href="#use-it-with-an-agent">MCP</a> · <a href="#import-from-figma">Figma import</a></p>
</div>

Newton is a native design app for mocking up interfaces quickly, by hand or with an AI agent. It needs no account or server and puts no limit on agent calls. Designs are ordinary files on your disk.

# AI USAGE DISCLAIMER

This project was HEAVILY AI assisted specifically using Claude Opus 5.6 to make a complete remake of Figma. Expect a lot of issues and bugs, report anything whenever you can.

## Showcase

| Design | Prototype |
| --- | --- |
| [![The editor with a landing page and a frosted glass player selected](docs/showcase/editor.png)](docs/showcase/editor.png) | [![Three linked mobile screens and the settings of a click interaction](docs/showcase/prototype.png)](docs/showcase/prototype.png) |
| **Components** | **Home** |
| [![A dashboard beside the component library](docs/showcase/components.png)](docs/showcase/components.png) | [![The home screen with device sizes and starter designs](docs/showcase/home.png)](docs/showcase/home.png) |

The starter designs shown here ship with Newton and were built through its MCP tools.

## Features

- **Draw:** frames, shapes, text, images, a pen tool, and boolean shapes that stay editable.
- **Style:** gradients, strokes, layer blur, background blur, glass, noise, texture, and shadows that follow any outline, including text.
- **Lay out:** auto layout with wrapping, plus edge pinning for ordinary frames.
- **Reuse:** components, variants, saved colors and text styles, and a starter kit.
- **Prototype:** click, hover, press and delay triggers, overlays, smart animate, and a play window.
- **Import and export:** Figma and SVG in, PNG and SVG out.

## Install

### Linux

Requires Rust 1.96 or newer and a graphics card with a Vulkan driver.

1. Install [Rust](https://rustup.rs) and the build packages for your distribution.

   | Distribution | Command |
   | --- | --- |
   | Arch | `sudo pacman -S --needed base-devel git fontconfig` |
   | Debian / Ubuntu | `sudo apt install build-essential git pkg-config libfontconfig1-dev` |
   | Fedora | `sudo dnf install gcc git pkgconf-pkg-config fontconfig-devel` |
   | openSUSE | `sudo zypper install gcc git pkg-config fontconfig-devel` |

2. Clone and install:

   ```sh
   git clone https://github.com/toasty-dev/Newton.git
   cd Newton
   cargo install --locked --path .
   ```

3. Run `newton`, or add it to your app launcher:

   ```sh
   install -Dm644 assets/newton.desktop ~/.local/share/applications/newton.desktop
   sed -i "s|^Exec=newton|Exec=$HOME/.cargo/bin/newton|" ~/.local/share/applications/newton.desktop
   install -Dm644 assets/newton.svg ~/.local/share/icons/hicolor/scalable/apps/newton.svg
   ```

A prebuilt x86_64 archive is also on the [Releases](https://github.com/toasty-dev/Newton/releases) page. It needs glibc 2.39 or newer.

### Windows

Download `newton-windows-x86_64.zip` from [Releases](https://github.com/toasty-dev/Newton/releases), extract it and run `newton.exe`. The build is unsigned, so SmartScreen may ask you to confirm.

<details>
<summary>Build from source</summary>

Install [Rust](https://rustup.rs) and [Visual Studio Build Tools](https://visualstudio.microsoft.com/downloads/#build-tools-for-visual-studio) with **Desktop development with C++**, then:

```powershell
git clone https://github.com/toasty-dev/Newton.git
cd Newton
cargo install --locked --path .
```

</details>

### macOS

Download `newton-macos-universal.zip` from [Releases](https://github.com/toasty-dev/Newton/releases), extract it and move **Newton** to Applications. It runs on Apple silicon and Intel, macOS 11 or newer. The build is not notarized, so clear the download flag once:

```sh
xattr -dr com.apple.quarantine /Applications/Newton.app
```

<details>
<summary>Build from source</summary>

Install [Rust](https://rustup.rs) and the Xcode command line tools (`xcode-select --install`), then:

```sh
git clone https://github.com/toasty-dev/Newton.git
cd Newton
cargo install --locked --path .
```

</details>

Newton is developed on Linux. The Windows and macOS builds have had little use so far.

## Use it with an agent

`newton mcp` is an MCP server over stdio. For Claude Code:

```sh
claude mcp add --scope user newton -- newton mcp
```

For other clients:

```json
{ "mcpServers": { "newton": { "command": "newton", "args": ["mcp"] } } }
```

If `newton` is not on your `PATH`, use its full path. On macOS that is `/Applications/Newton.app/Contents/MacOS/newton`.

Edits to a design that is open in the app appear live and can be undone. Otherwise the agent works on the file directly. The `screenshot` tool shows agents the same rendering you see.

## Import from Figma

Choose **Import from Figma** on the home screen, then enter a file link and a personal access token that can read file content. The token is used for that import and never saved. Each import makes one request for the file and one for its images, and the answer is kept for a day so a retry uses no more of your quota. Anything Newton can't represent is listed afterwards.

## Development

```sh
cargo fmt --check
cargo clippy --locked --all-targets
cargo test --locked
cargo build --release --locked
python3 .github/smoke.py target/release/newton
```

Version tags build the Linux, Windows and macOS archives and publish them as a release. The full test suite is not included in the public checkout.

## License

[MIT](LICENSE). Newton includes the [Inter](assets/fonts/Inter-LICENSE.txt) typeface and [Lucide](assets/fonts/Lucide-LICENSE.txt) icons under their own licenses.
