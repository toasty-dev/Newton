<p align="center"><img src="assets/newton.svg" width="96" alt=""></p>

<h1 align="center">Newton</h1>

<p align="center">Design interfaces on your own computer, by hand or with an AI agent.</p>

<p align="center">
  <img src="https://img.shields.io/badge/license-MIT-3884ff" alt="MIT license">
  <img src="https://img.shields.io/badge/rust-1.96%2B-dea584?logo=rust&logoColor=white" alt="Rust 1.96 or newer">
  <img src="https://img.shields.io/badge/platform-Linux-fcc624?logo=linux&logoColor=black" alt="Linux">
  <img src="https://img.shields.io/badge/MCP-built%20in-7c5cff" alt="MCP built in">
</p>

![The Newton editor with a three-screen mobile app](assets/readme/editor.png)

Newton is a native design app for mocking up interfaces quickly. There is no account, no server and no limit on agent calls. Designs are ordinary files on your disk.

## What it does

- **Draw:** frames, shapes, text, images, a pen tool, and boolean shapes that stay editable
- **Style:** gradients, strokes, layer blur, background blur, glass, noise, texture, and shadows that follow any outline, including text
- **Lay out:** auto layout with wrapping, plus edge pinning for ordinary frames
- **Reuse:** components, variants, saved colors and text styles, and a starter kit of ready components
- **Prototype:** click, hover, press and delay triggers, overlays, smart animate, and a play window
- **Bring in and out:** import from Figma and SVG, export PNG and SVG

## Install

Newton needs Rust 1.96 or newer and a graphics card with Vulkan.

```sh
cargo install --path .
```

To add it to your app launcher:

```sh
install -Dm644 assets/newton.desktop ~/.local/share/applications/newton.desktop
sed -i "s|^Exec=newton|Exec=$(command -v newton)|" ~/.local/share/applications/newton.desktop
install -Dm644 assets/newton.svg ~/.local/share/icons/hicolor/scalable/apps/newton.svg
```

Designs are saved to `~/Documents/Newton` as you work.

## Use it with an agent

`newton mcp` is an MCP server over stdio. For Claude Code:

```sh
claude mcp add --scope user newton -- newton mcp
```

For other clients:

```json
{ "mcpServers": { "newton": { "command": "newton", "args": ["mcp"] } } }
```

If a design is open in the app, the agent's edits appear there live and can be undone. If it isn't, the agent works on the file directly. Agents see the same rendering you do through the `screenshot` tool.

The landing page below was built by a script using only these tools. It ships as one of the starter designs.

![A landing page built through MCP](assets/readme/landing.png)

## Import from Figma

Choose **Import from Figma** on the home screen, then enter a file link and a personal access token with file content access. The token is used for that import and never saved. An import makes one request to Figma for the file and one for its images, and keeps the answer for a day so trying again is free. Anything Newton can't represent is listed afterwards.

## Good to know

- Only Linux is tested. The live agent connection uses Unix sockets, so Windows would need extra work.
- Each text layer has a single style.
- There is no collaboration, plugin system or code export.

## License

[MIT](LICENSE). Newton includes the [Inter](assets/fonts/Inter-LICENSE.txt) typeface and [Lucide](assets/fonts/Lucide-LICENSE.txt) icons under their own licenses.
