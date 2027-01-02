# The user's terminal

Status: built (2027-01). The user wanted a real shell inside codado, and agents that can hand them a
command as a button instead of text to copy.

## What it is

- **A terminal pane** under the conversation (Ctrl+`): real shells (PowerShell, Command Prompt, Git Bash on
  Windows; the login shell elsewhere), several tabs per session, opened in the session's folder.
- **Run** on every fenced command block of an agent's answer whose language is a shell. A click types the
  command into a terminal of that shell and presses Enter. Nothing runs without the click.
- **`terminal`**, a read-only tool: the agent reads what the user's terminal printed when they refer to it.
  It cannot type. `explore` agents do not get it.
- **Add to chat**: text selected in the terminal goes into the message being written.

## How it works

- Terminals live in the daemon (`crates/codado-tools/src/terminal/`), one PTY each (`portable-pty`), so
  they outlive the window. Each keeps its last 1 MB of output and a `vt100` screen for the tool.
- A viewer (`attach_terminal`) gets output in chunks of at most 48 KB and acknowledges them; at most 256 KB
  are on the way, so a flood of output never blocks the app.
- The daemon itself answers a program's questions about the cursor and the device. The client never does, so
  a reload cannot type an old answer into the shell.
- A Run reuses a terminal that is back at its prompt (it waits 0.7 s for one), else opens another. The first prompt
  of a shell is remembered whatever it looks like; the prompt of an unfinished statement (`>`, `>>`) is not a free one.
  What is typed while a new shell starts waits and follows the command; Ctrl+C drops both.
- A block with prompts in it gets no button when a command goes on in the next line: part of it would be left out.
- Someone who attaches after more than 1 MB of output gets the terminal's modes (the other screen, keys, mouse) too.
- On Windows several lines are typed one by one: ConPTY garbles the marks of a bracketed paste.
- The child environment leaves out codado's own variables and provider keys (`childenv.rs`).

## Limits

- No counterpart in the terminal UI. Run only on Windows so far; the Unix side is covered by CI tests only.
