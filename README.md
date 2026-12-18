<h1 align="center">
  <img src="assets/jot_icon.png" alt="Jot" width="256">
  <br>
  Jot
</h1>
A text editor heavily inspired by Vim and Neovim, for anyone who's dumb enough to try it.

Written in Rust with [egui](https://github.com/emilk/egui).

## Features

Way too many... This was meant to be a small **2 day** project

## Install from Source

Requires [Rust](https://rustup.rs).

```bash
git clone https://github.com/Euq1rneh/Jot.git
cd Jot
cargo build --release        # optimized build, in target/release
```

The executable is unsigned, so Windows SmartScreen or antivirus may show a warning.

## Usage

Open it and type :help in **command mode**

## Configuration

```bash
:help
```

### Syntax highlighting packs

Each language is a folder in `grammars/` containing a `manifest.jot` (for example `ext rs`), the compiled tree-sitter grammar (`.dll` on Windows) and a `highlights.scm` query. Drop one in while Jot runs and it is picked up. `:syntax` lists what was found.

## Notes

- Language servers and shell commands run programs on your machine. Only use ones you trust.
- Files sourced from `settings.jot` cannot run shell commands.
