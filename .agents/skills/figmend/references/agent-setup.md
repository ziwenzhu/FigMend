# Cross-Agent MCP & Skill Setup Guide

Copy-paste setup instructions for connecting **FigMend** (`figmend mcp` + `SKILL.md`) across all major AI coding and desktop agents.

---

## 0. Prerequisite: Install & Verify `figmend`

Ensure the `figmend` (`figmend.exe` on Windows) binary is on your `PATH`:

```bash
# Build & install from source (Rust 1.95+)
cargo install --git https://github.com/ziwenzhu/FigMend figmend-cli --locked

# Verify the PDF engine, fonts, Ghostscript, and Illustrator reachability
figmend doctor
```

> **Windows Note**: If `figmend.exe` is not on the GUI process `PATH`, set `"command"` in MCP JSON configs to the full path (for example `"C:\\Users\\<you>\\.cargo\\bin\\figmend.exe"`).

---

## 1. Google Antigravity

- **Workspace Skill Auto-Discovery**: Included out of the box via [`.agents/skills/figmend/SKILL.md`](../SKILL.md) whenever a repository contains `.agents/skills/figmend/`.
- **Global Skill Install** (all workspaces):
  ```bash
  # macOS / Linux
  mkdir -p ~/.gemini/config/skills && cp -R .agents/skills/figmend ~/.gemini/config/skills/figmend
  ```
  ```powershell
  # Windows (PowerShell)
  New-Item -ItemType Directory -Force "$HOME\.gemini\config\skills" | Out-Null
  Copy-Item -Recurse -Force .agents\skills\figmend "$HOME\.gemini\config\skills\figmend"
  ```
- **MCP Server (`~/.gemini/config/mcp_config.json`)**:
  ```json
  {
    "mcpServers": {
      "figmend": {
        "command": "figmend",
        "args": ["mcp", "--tools-mode", "auto"]
      }
    }
  }
  ```

---

## 2. Claude Code

- **Workspace Skill Auto-Discovery**: Included out of the box via [`.claude/skills/figmend/SKILL.md`](../../../../.claude/skills/figmend/SKILL.md).
- **Global Skill Install** (`~/.claude/skills/figmend/` — copy `.agents/skills/figmend/` so `./references/` stays self-contained):
  ```bash
  # macOS / Linux
  mkdir -p ~/.claude/skills && cp -R .agents/skills/figmend ~/.claude/skills/figmend
  ```
  ```powershell
  # Windows (PowerShell)
  New-Item -ItemType Directory -Force "$HOME\.claude\skills" | Out-Null
  Copy-Item -Recurse -Force .agents\skills\figmend "$HOME\.claude\skills\figmend"
  ```
- **MCP Server (CLI one-liner or project `.mcp.json`)**:
  ```bash
  claude mcp add --scope user figmend -- figmend mcp --tools-mode auto
  ```
  Or check `.mcp.json` into your manuscript repository root:
  ```json
  {
    "mcpServers": {
      "figmend": {
        "command": "figmend",
        "args": ["mcp", "--tools-mode", "auto"]
      }
    }
  }
  ```

---

## 3. Claude Desktop

- **MCP Server (`claude_desktop_config.json`)**:
  - **macOS**: `~/Library/Application Support/Claude/claude_desktop_config.json`
  - **Windows**: `%APPDATA%\Claude\claude_desktop_config.json`
  ```json
  {
    "mcpServers": {
      "figmend": {
        "command": "figmend",
        "args": ["mcp", "--tools-mode", "auto"]
      }
    }
  }
  ```
- **Agent Skill Package**: Zip the `.agents/skills/figmend` folder (`figmend-skill.zip` containing `figmend/SKILL.md` and `figmend/references/*.md`) and upload it under **Settings -> Capabilities -> Skills** in Claude Desktop, or attach root `SKILL.md` to a Claude Project's knowledge base.

---

## 4. OpenAI Codex (CLI & App)

- **Workspace Skill Auto-Discovery**: Automatically discovered from [`.agents/skills/figmend/SKILL.md`](../SKILL.md).
- **Global Skill Install** (`~/.agents/skills/figmend/`):
  ```bash
  # macOS / Linux
  mkdir -p ~/.agents/skills && cp -R .agents/skills/figmend ~/.agents/skills/figmend
  ```
  ```powershell
  # Windows (PowerShell)
  New-Item -ItemType Directory -Force "$HOME\.agents\skills" | Out-Null
  Copy-Item -Recurse -Force .agents\skills\figmend "$HOME\.agents\skills\figmend"
  ```
- **MCP Server (`codex mcp add` or `~/.codex/config.toml`)**:
  ```bash
  codex mcp add figmend -- figmend mcp --tools-mode auto
  ```
  Or add directly to `~/.codex/config.toml`:
  ```toml
  [mcp_servers.figmend]
  command = "figmend"
  args = ["mcp", "--tools-mode", "auto"]
  ```

---

## 5. Cursor

- **Skill Install** (project `.cursor/skills/figmend/` or global `~/.cursor/skills/figmend/`):
  ```bash
  # Global install (macOS / Linux)
  mkdir -p ~/.cursor/skills && cp -R .agents/skills/figmend ~/.cursor/skills/figmend
  ```
  ```powershell
  # Global install (Windows PowerShell)
  New-Item -ItemType Directory -Force "$HOME\.cursor\skills" | Out-Null
  Copy-Item -Recurse -Force .agents\skills\figmend "$HOME\.cursor\skills\figmend"
  ```
- **MCP Server (`.cursor/mcp.json` or `~/.cursor/mcp.json`)**:
  ```json
  {
    "mcpServers": {
      "figmend": {
        "command": "figmend",
        "args": ["mcp", "--tools-mode", "auto"]
      }
    }
  }
  ```

---

## 6. Gemini CLI

- **Workspace Skill Auto-Discovery**: Automatically discovered from `.agents/skills/figmend/SKILL.md` (or install globally to `~/.gemini/skills/figmend/` / `~/.agents/skills/figmend/`).
- **MCP Server (`gemini mcp add` or `~/.gemini/settings.json`)**:
  ```bash
  gemini mcp add figmend figmend mcp --tools-mode auto
  ```
  Or add to `~/.gemini/settings.json` (or workspace `.gemini/settings.json`):
  ```json
  {
    "mcpServers": {
      "figmend": {
        "command": "figmend",
        "args": ["mcp", "--tools-mode", "auto"]
      }
    }
  }
  ```

---

## 7. Windsurf

- **Skill Install** (workspace `.windsurf/skills/figmend/` or global `~/.codeium/windsurf/skills/figmend/`):
  ```bash
  # Global install (macOS / Linux)
  mkdir -p ~/.codeium/windsurf/skills && cp -R .agents/skills/figmend ~/.codeium/windsurf/skills/figmend
  ```
  ```powershell
  # Global install (Windows PowerShell)
  New-Item -ItemType Directory -Force "$HOME\.codeium\windsurf\skills" | Out-Null
  Copy-Item -Recurse -Force .agents\skills\figmend "$HOME\.codeium\windsurf\skills\figmend"
  ```
- **MCP Server (`~/.codeium/windsurf/mcp_config.json`)**:
  ```json
  {
    "mcpServers": {
      "figmend": {
        "command": "figmend",
        "args": ["mcp", "--tools-mode", "auto"]
      }
    }
  }
  ```

---

## 8. OpenCode

- **Workspace Skill Auto-Discovery**: Automatically discovered from [`.agents/skills/figmend/SKILL.md`](../SKILL.md) and [`.claude/skills/figmend/SKILL.md`](../../../../.claude/skills/figmend/SKILL.md) (or install globally to `~/.config/opencode/skills/figmend/`).
- **MCP Server (`opencode.json` or `~/.config/opencode/opencode.json`)**:
  ```json
  {
    "$schema": "https://opencode.ai/config.json",
    "mcp": {
      "figmend": {
        "type": "local",
        "command": ["figmend", "mcp", "--tools-mode", "auto"],
        "enabled": true
      }
    }
  }
  ```

---

## 9. Optional Environment Variables

Inject any of the following via `"env": { ... }` in your MCP configuration or shell profile:

| Variable | Values / Example | Effect |
|---|---|---|
| `FIGMEND_TOOLS_MODE` | `auto` \| `headless` \| `all` | Controls `tools/list` filtering (`17` headless tools vs. all `29` tools). |
| `FIGMEND_PROFILES_DIR` | `/path/to/lab-profiles` | Loads custom `*.yaml` journal profiles on top of the 10 built-in profiles. |
| `FIGMEND_CORPUS_DIR` | `/path/to/private-corpus` | Default corpus directory for `figmend corpus`. |
