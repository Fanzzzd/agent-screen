# Settings window redesign: brief

Agent Screen is a menu bar app. Its only real window is Settings (`apps/macos/src/ui/setup.rs`); it opens by itself when a permission is missing at launch and from Settings… after. The owner calls it the app's home page and wants its UI/UX improved. Several designers each build one direction as high-fidelity HTML; the owner compares them with the restoration.

## Read first
- `current.html` (this folder): pixel-faithful restoration of today's window, with a prototype control strip. Reuse its CSS tokens, fonts, icons, the PingFang 98.8% scaling trick and the control strip pattern.
- `inventory.md` (this folder): every row, its copy in both languages, its states and actions, the tokens. Your design must still cover every row and every state listed there, or say explicitly in the page which row you dropped/merged and why.
- `CONTEXT.md` at the repo root for exact domain names (Agent Display, Autonomy Mode, Takeover, Input Queue...).

## Problems with today's window (from review)
1. Onboarding and settings share one long 520 px column (max 760 high, then scrolls). After setup, the first screen is still three green "已开启" permission rows; what the user wants at a glance (is an agent connected, is anything running, is anything broken) is not there or is buried in the Agents section.
2. Every row has the same 34 px tinted badge; the display icon stands for six different rows. Badges repeat what the right-side text says and add noise.
3. Risky switches ("允许 agent 使用你的屏幕", "不拦截任何弹窗与 app") sit right under Autonomy with the same weight as harmless ones; the latter's detail wraps to three lines.
4. The Agents section shows seven client rows each with its own button, a primary "一键接入全部 (3)" above rows that are broken (Cursor old path, Zed invalid config); errors don't lead. "其他客户端" is a row of cryptic links (JSON, OpenCode, TOML, 命令).
5. "Agent 显示器" mixes a performance helper (流畅切换显示器), looks (壁纸), arrangement (放在屏幕哪一侧, 你的屏幕), an integration (AeroSpace) and an experimental option (中转区).
6. The footer note about permissions and the Done button show even when everything is set up; Done duplicates the close button.
7. First launch and steady state are the same layout with rows hidden; there is no sense of progress through setup (permissions → connect an agent → try the test prompt).

## Constraints (owner's taste, from past feedback)
- It must look like it belongs to this app: dark native Mac card family (theme.rs colors: blue accent = you are in control / primary, orange = needs you, green = on, red = YOLO/danger), system font, 13 / 12.5 / 11.5 / 11 pt sizes, 12 pt section radius. No web/SaaS look: no eyebrow labels over giant headlines, no marketing hero, no gradient blobs, no generic icon-in-square feature grids, no fake numbers. The owner rejected a past redesign as "好 AI" for exactly that.
- Chinese copy is primary: tight leading, one short sentence per line, fixed labels must fit on one line in both languages. Every string has an English twin (UI copy is always bilingual: `t("English", "中文")`). Reuse the code's strings where the meaning is unchanged; new copy must be short, factual, no filler.
- The app is built with GPUI (Rust), not AppKit: anything you draw must be buildable with flex divs, text, SVG icons, images, scroll. No native-only materials needed; consistency matters more than Liquid Glass.
- Window width may change if your direction needs it (say why), but it must fit a 13-inch MacBook screen (max ~760 pt tall visible).
- Don't invent features the app lacks. You may surface existing state that the shell already knows (live Agent Displays, sessions, Review Displays, Autonomy Mode) if `apps/macos/src/ui/shell.rs` / `peek.rs` / CONTEXT.md show it exists; say in the page where the data comes from.

## Deliverable
- `docs/prototypes/settings/vN-<slug>.html`, self-contained, assets by relative path like current.html. Default: 中文, dark, Ready state with a realistic mix (Claude Code live, Cursor old path, one Review Display etc. if your design shows displays). The control strip must switch at least: language, Ready / First launch, and the error/attention states your design handles. Interactive where it explains the UX (switching, expanding, confirming).
- Next to the window (outside it, in the control strip area or beside it), 3 to 6 short notes in Chinese: what changed vs today and why. Plain sentences, no headings soup.
- Verify with Ardia (owner's browser only, no other browser tools): `mkdir -p /tmp/as-vN && cd /tmp/as-vN`, `ardia browse open http://127.0.0.1:8791/docs/prototypes/settings/vN-<slug>.html`, `ardia browse set viewport 1400 900 2`, screenshot, `sips -Z 1400`, Read, fix, at least two rounds, both languages and both states. Check Chinese wrapping carefully. `ardia browse close` at the end. Do not touch the app, cargo or e2e; edit only your own file.
- Final report max 15 lines: file, the idea in 2 sentences, what moved where, known gaps.
