# Product Marketing Context

**Document version:** v2
**Last updated:** 2026-12-08

## Product Overview
**One-liner:** One Neovim, every window a real terminal pane.
**What it does:** `neopane` runs one Neovim instance in the background as a daemon and renders each Neovim window inside its own real terminal multiplexer pane. `:vsplit` and `:split` open real panes in tmux, zellij, Rex, herdr, the Herdr app, or Tern with zero config, pickers open as floating panes where supported, and every attached terminal shares the same buffers, registers, undo history, and language servers. Without a multiplexer, it still runs as a detachable Neovim daemon you can attach to from any terminal.
**Product category:** Neovim terminal frontend / multiplexer-integrated editor daemon (developer CLI tool)
**Product type:** Open-source CLI tool (MIT licensed, Rust)
**Business model:** Free and open source (MIT), supported via GitHub Sponsors (`github.com/sponsors/ian-pascoe`).

## Target Audience
**Target companies:** Individual developers and small engineering teams using terminal-native workflows (no B2B sales motion).
**Decision-makers:** Individual terminal power users (engineers who maintain their own dotfiles, Neovim config, and multiplexer setup).
**Primary use case:** Treating Neovim windows as first-class panes inside your terminal multiplexer (tmux, zellij, Rex, herdr, Herdr app, Tern) so you can mix editor windows with shells, test runners, and coding agents while running only one Neovim and one set of LSPs.
**Jobs to be done:**
- Stop fighting two nested layout managers (Neovim splits inside multiplexer panes) and let one multiplexer arrange code, shells, and coding agents side by side.
- Open files in multiple panes or terminals without spawning duplicate `rust-analyzer` / `ts_ls` / LSP instances or losing shared registers, buffers, and undo history.
- Keep a persistent Neovim session alive in the background, attach to it from any terminal, and use `EDITOR=neopane` cleanly even inside `:terminal`.
**Use cases:**
- Coding with terminal AI agents (Claude Code, Codex, etc.) alongside Neovim buffers in the same tmux/zellij/Rex layout, zooming or rearranging individual Neovim windows just like shell panes.
- Splitting a second terminal pane with tmux (`Ctrl-b "`), running `neopane attach notes.md`, and yanking/pasting directly across panes with shared registers and one `rust-analyzer`.
- Running `:vsplit` or opening a Telescope/Snacks picker and having it land in a real tmux/zellij/Rex pane or floating pane without extra config.
- Pairing a standalone terminal with a tiling window manager (e.g. Ghostty + AeroSpace) through `~/.config/neopane/init.lua` so each Neovim window becomes an OS-level tiled window.

## Personas
| Persona | Cares about | Challenge | Value we promise |
|---------|-------------|-----------|------------------|
| **Neovim + tmux/zellij daily driver** | Fast keyboard navigation, clean pane layouts, low RAM usage, not breaking existing plugins | Constantly juggling Neovim splits inside tmux panes (`vim-tmux-navigator` hacks) or spawning multiple `nvim` processes that duplicate LSPs and split registers | Run `neopane` instead of `nvim`: `:vsplit` opens a real tmux/zellij pane, multiplexer keys and `<C-w>h/j/k/l` work both ways, and every pane shares one Neovim and one LSP. |
| **Next-gen multiplexer / workspace user (Rex, herdr, Herdr app, Tern)** | Modern workspace/block-based terminals, mixing coding agents and editors fluidly | Traditional Neovim traps all windows inside a single block/pane | Native zero-config integration built in for Rex, herdr, Herdr app, and Tern, including floating pickers where supported and tab page areas. |
| **Tinkerer / WM power user (Ghostty + AeroSpace, Hyprland, etc.)** | Making the OS window manager or custom terminal script the single source of truth for layout | No clean way to turn Neovim windows into OS windows without giving up terminal rendering | Write a tiny Lua provider in `~/.config/neopane/init.lua` to pair any terminal with any layout manager, tested with `neopane provider check`. |

## Problems & Pain Points
**Core problem:** Terminal developers live with two competing window managers: Neovim's internal splits and their terminal multiplexer's panes.
**Why alternatives fall short:**
- Keeping everything in one Neovim pane means you cannot freely interleave shells, logs, or coding agent panes between two open files, nor use native multiplexer zoom/float/rearrange on a single buffer.
- Opening multiple `nvim` processes in separate panes fragments registers, buffers, jumplists, and undo history, and multiplies heavy LSP memory usage (multiple `rust-analyzer` or `ts_ls` processes on the same repo).
- `vim-tmux-navigator` / `smart-splits.nvim` paper over focus switching between the two worlds, but the two layout trees remain completely separate.
- GUI frontends (`neovide`, etc.) pull you out of your terminal multiplexer altogether.
**What it costs them:** Wasted RAM and CPU from duplicate LSPs, mental overhead remembering which prefix/chord moves or resizes which layer, and clumsy workarounds whenever you want a file next to a shell or agent pane.
**Emotional tension:** Friction and annoyance at having to maintain fragile glue plugins (`vim-tmux-navigator`, custom tmux bindings) for something that should feel unified like `emacsclient` frames, only native to your terminal multiplexer.

## Competitive Landscape
**Direct:** `alexrlocke/neorex` (original Zig project that `neopane` forked from and credited) — focused specifically on Rex; `neopane` was rewritten in Rust and expanded with built-in providers for tmux, zellij, herdr, Herdr app, and Tern, plain-terminal daemon mode, and Lua-configurable custom pane providers.
**Secondary:** `vim-tmux-navigator` / `smart-splits.nvim` — bridges focus/resize keybindings across Neovim and tmux/zellij/WezTerm, but Neovim splits are still trapped inside a single multiplexer pane.
**Secondary:** `nvim --server` / `--remote` — sends files to an existing Neovim, but still displays everything inside one terminal pane instead of spawning independent panes per window.
**Indirect:** Running multiple `nvim` instances in separate panes — trivial to do, but loses shared buffers/registers/undo and spawns N copies of every LSP.
**Indirect:** `emacsclient` daemon mode — the closest conceptual precedent (one editor daemon, multiple independent OS/terminal frames), but for Emacs rather than Neovim, and without automatic multiplexer split/float orchestration from `:vsplit` and pickers.

## Differentiation
**Key differentiators:**
- Real multiplexer panes driven directly by Neovim's external windows (`:vsplit`, `:split`, focusable float groups / pickers, tab pages).
- Zero-config built-in support for six environments: tmux, zellij, Rex, herdr, the Herdr app, and Tern, plus fallback daemon mode in any plain terminal.
- Shared single Neovim daemon: one set of buffers, registers, undo trees, and language servers across every pane and attached terminal (`neopane attach`).
- Extensible Lua provider architecture (`~/.config/neopane/init.lua`) that lets users pair any terminal with any layout manager (e.g., Ghostty + AeroSpace).
- Thoughtful terminal ergonomics: raw mode stays in the per-pane helper so a daemon crash never bricks your shell; `EDITOR=neopane` works even inside `:terminal` as a waited split; closing the last pane with unsaved changes keeps the daemon alive and prompts to reattach next time you open that file.
**How we do it differently:** Instead of hacking keybindings on top of Neovim's internal split grid, `neopane` runs Neovim headless with external windows (`ext_windows`), intercepts window/layout/float events in a small Lua shim (`windows.lua`), and asks a pluggable `PaneProvider` to open, place, focus, and close real terminal panes that attach over a framed Unix socket protocol.
**Why that's better:** One layout system (your multiplexer) manages both code and non-code panes, while one Neovim process manages all editor state and LSPs.
**Why customers choose us:** They already love Neovim and their multiplexer, and want `:vsplit` to just be a real pane without writing custom glue scripts or paying for N copies of `rust-analyzer`.

## Objections
| Objection | Response |
|-----------|----------|
| "Why does it need Neovim 0.12?" | `neopane` relies on Neovim's external windows support and 0.12 UI/redraw behavior. Neovim 0.12 is required on `PATH`. |
| "What about input latency and rendering glitches?" | The renderer is tested frame-by-frame against Ghostty's real terminal emulator (`ghostty-vt` golden tests), passes terminal fds directly to the daemon on Unix (`fd` transport), and includes built-in latency tracing (`docs/latency.md`). |
| "Does it break my Neovim config and plugins?" | Most plugins work as usual, and `vim.g.neopane = 1` is set before your config loads so you can guard the few plugins that don't fit (like `smear-cursor.nvim`). Current limitations (`laststatus=3`, `tabpagebuflist()`, `<C-w>H/J/K/L`) are documented upfront in the README. |
| "Isn't this still very early / mostly AI-written?" | Yes, it's `v0.3.1` and explicitly marked early and rough. The architecture is documented across 22 ADRs, tested against real Neovim and real multiplexers in CI, and verified against Ghostty's VT emulator. Early adopters who file bugs help shape it directly. |
| "What happens if the daemon crashes? Does it trash my terminal or lose unsaved work?" | Each pane's thin attach helper owns raw mode and restores your terminal cleanly on crash. If you close the last pane with unsaved buffers, the daemon stays alive, records the unsaved paths, and prompts to reattach next time you open the file. |
| "Does it work on Linux?" | It compiles and passes the automated test suite on Linux CI, though it hasn't been heavily daily-driven on Linux yet (tracked in Discussion #304). Linux testers and bug reports are actively wanted. |

**Anti-persona:**
- Developers who use VS Code, Cursor, or GUI-only Neovim (`neovide`) and don't live in a terminal multiplexer.
- Users on older Neovim versions (0.9–0.11) who can't upgrade to Neovim 0.12+.
- Users who want a zero-rough-edges, battle-tested daily driver with 100% plugin compatibility on day one (especially heavy users of sidebar/layout-manager plugins or complex `tabpagebuflist()` tablines).

## Switching Dynamics
**Push:** Annoyance with nested Neovim splits inside tmux/zellij panes, duplicate `rust-analyzer`/LSP RAM spikes from running multiple `nvim` instances, and wanting to weave coding agent panes freely around open code buffers.
**Pull:** Seeing `:vsplit` open a real tmux/Rex/zellij pane in a 30-second video, yanking in one pane and pasting in an independently attached pane, and having pickers pop up as real floating panes with zero config.
**Habit:** Muscle memory for `nvim` + `vim-tmux-navigator` and fear of breaking a carefully tuned Neovim config.
**Anxiety:** Worrying that an external-window daemon will feel laggy, mangle colors/highlights, break favorite plugins, or eat unsaved work if a pane closes.

## Customer Language
**How they describe the problem:**
- [NEED: verbatim quotes from early users / HN / Reddit comments once launched]
- Likely natural framing: "fighting two sets of splits", "nested tmux panes and vim splits", "running 3 copies of rust-analyzer just to edit files in different panes", "like emacsclient frames for Neovim".
**How they describe us:**
- [NEED: verbatim quotes from early users once launched]
**Words to use:** real terminal pane, one Neovim in the background, shared buffers / registers / undo / LSP, zero config, daemon, attach, floating pane, pane provider, `:vsplit`, `rust-analyzer`.
**Words to avoid:** revolutionary, seamless, game-changing, next-gen, AI-powered, supercharge, unlock, platform, bloat-free.
**Glossary:**
| Term | Meaning |
|------|---------|
| Daemon | The background `neopane` process running one embedded Neovim (`--embed --headless`). |
| Pane provider | The multiplexer or terminal+layout backend (`tmux`, `zellij`, `rex`, `herdr`, `herdr-app`, `tern`, or custom Lua) that opens, places, focuses, and closes real panes. |
| Float group pane | A floating multiplexer pane holding a focusable Neovim float and its attached floats (such as a Telescope/Snacks picker and its preview). |
| Tab page area | A multiplexer tab, window, or floating container holding a Neovim tab page's panes. |
| Kept daemon | A daemon started with `--detach` that stays running even after its last pane closes. |
| Self-attach | Running `neopane` or `neopane attach` in a terminal directly (as opposed to a daemon-spawned pane attach). |

## Brand Voice
Built from `ian-voice` (`public-and-technical.md`) and the existing README tone.

| Attribute | Means | Doesn't mean | Example line |
|-----------|-------|--------------|--------------|
| Direct & concrete | Lead with what happens on screen, exact commands, and exact mechanics | Vague slogans or feature fluff | "`:vsplit` in neopane opens a real pane in your terminal multiplexer, and closing that pane closes the window." |
| Mechanistic | Explain how it works with real nouns, versions, and tradeoffs | Marketing adjectives ("seamless", "blazingly fast") | "Neovim runs once in the background, so every pane shares its buffers, registers, undo, and one `rust-analyzer`." |
| Epistemically honest | Name version requirements, AI-assisted history, Linux status, and rough edges plainly | Overselling maturity or hiding limitations | "It needs Neovim 0.12 or later, on macOS or Linux. Linux builds and passes CI tests, though I haven't daily-driven it live there yet." |
| Builder peer-to-peer | Talk like an engineer showing another engineer a tool they built for their own workflow | Pitching, lecturing, or engagement-baiting | "Curious how people using Neovim alongside coding agents in tmux or zellij are laying out their panes right now." |

**Tone by context:**
- Support / Issues: Crisp, grateful, diagnostic; ask for logs (`NEOPANE_LOG=debug` or `neopane provider check`) and give exact repro/fix paths.
- Launch (HN / Reddit / X): Point-first demo + mechanism + honest caveats; zero hype, zero exclamation marks in feature claims.
- Errors / Docs: One clear line explaining what happened and what command fixes it.
- Outreach / Maintainer DMs: Short, peer-to-peer, specific reason for reaching out, tiny or zero ask.
- Social: Plain text on X (zero backticks, zero bullet lists, zero emojis, zero em-dashes), native demo video attached.
**Terms we own:** One Neovim, every window a real terminal pane; pane provider; `neopane attach`.
**Never use (and why):**
- Em-dashes (`—`), en-dashes (`–`), spaced hyphens (` - `), semicolons (`;`) in Ian's prose — breaks Ian's voice rules.
- Contrast reveals ("It's not X, it's Y"), negation triads ("No X, no Y, no Z"), hype words ("seamless", "game-changing", "blazingly fast") — reads as AI slop and immediately triggers skepticism on HN and r/neovim.
- Claiming Linux is "battle-tested" — factually unsupported until live Linux reports come in (Discussion #304).

## Proof Points
**Metrics:**
- Currently `v0.3.1`, 36 GitHub stars, 22 documented ADRs, 6 built-in pane providers (`tmux`, `zellij`, `rex`, `herdr`, `herdr-app`, `tern`).
- Installable via 3 channels (`install.sh`, Homebrew tap, `cargo install --locked neopane`).
- Rendering verified against Ghostty's terminal emulator (`ghostty-vt`) via golden frame tests; real Neovim + real multiplexer integration tests in CI on macOS and Linux.
**Customers:** Early open-source adopters (36 stargazers as of 2026-12-08).
**Testimonials:**
- [NEED: collect real quotes from HN/Reddit/Discord early adopters post-launch]
**Value themes:**
| Theme | Proof |
|-------|-------|
| Real panes, not simulated splits | 5 scripted demo videos in README showing `:vsplit`, `:split`, floating pickers, and multiplexer-native focus/close in tmux, Rex, zellij, herdr, and Herdr app |
| Shared editor state & single LSP | Demo shows `K` hover via shared `rust-analyzer`, `yy` in one pane, tmux-native split + `neopane attach notes.md`, and `p` pasting across panes |
| Zero config for major multiplexers | Built-in detection + verification (`find`) for tmux 3.2+, zellij 0.46+, Rex, herdr 0.9.5+, Herdr app, and Tern 1.0.0+ (protocol 87+) |
| Safe daemon ergonomics | Helper-owned raw mode, `unsaved` reattach prompt when closing last dirty pane, `EDITOR=neopane` waited splits inside `:terminal` |

## Goals
**Business goal:** Attract active early adopters, GitHub stars, real-world bug reports (especially on Linux and across diverse Neovim configs), and eventual GitHub Sponsors / contributor momentum.
**Conversion action:** Watch the 30s demo -> install via `brew` / `install.sh` / `cargo` -> run `neopane` in their multiplexer -> star the repo or open an issue/discussion with feedback.
**Current metrics:** 36 GitHub stars, `v0.3.1` released 2026-12-25, no public launch yet.

## Learnings
*Decisions and tested lessons. Newest first. Keep it to about 20 active entries.*
| Date | Learning | Evidence | Applies to | Status |
|------|----------|----------|------------|--------|
| | | | | |

## Changelog
*Newest first. One line per revision: what changed and why.*
- v2 (2026-12-08) — Replaced closed issue #43 with Discussion #304 for live Linux testing and custom pane providers.
- v1 (2026-12-08) — Initial context auto-drafted from the neopane codebase and GitHub repo.
