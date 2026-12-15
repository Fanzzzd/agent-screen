---
default: patch
---

`AgentScreen` CLI now uses `clap` for standardized `--version` output on the root command, `--help` on the root command and subcommands (`mcp`, `colorsync`, `permissions`, `state`, `diagnostics`), and structured argument error messages when flags or subcommands are misused.
