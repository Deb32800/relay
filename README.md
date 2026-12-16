# Relay

**Tell your PC what to do. It does it, fast, with any AI model, including free and local ones.**

```
relay "email Ravi the weekly report and attach the PDF from Downloads"
```

Relay is an open-source agent for Windows that operates your apps for you. You type or speak a task, from the PC or from your phone, and Relay does it in the real apps on your screen.

## Why it's fast

Most screen agents work in a loop: take a screenshot, ask the model, do one step, then take another screenshot and ask again. A ten-step task costs ten model calls, and you wait for every one.

Relay works differently:

1. **The model predicts and Relay checks.** The model writes the whole plan at once. After each step it says what should be true next: `expect window "New message"`, `expect value "To" "ravi@…"`. Relay checks those expectations itself against the app's own list of buttons and fields, which takes milliseconds. The model is only called again when something unexpected happens, so a typical task takes one or two model calls instead of one per step.
2. **It doesn't need the mouse.** Relay presses buttons and fills in fields directly through Windows UI Automation. It doesn't move your cursor, and it can't misclick.
3. **It opens things directly.** It launches apps, websites, files and Settings pages without clicking through menus.
4. **Skills get faster with use.** Do a task once and Relay saves it as a skill. Next time it runs without asking the model at all.
5. **Steps run while the reply is still arriving.** The model's reply streams in, and each line runs as soon as it's complete.

To see the difference on a simulated app (no key, no network, nothing on your PC is touched):

```
relay demo
```

## Any model

Pick a model with one setting, `provider:model`:

| Where | Examples |
|---|---|
| Free, on your PC | `ollama:<model>`, `lmstudio:<model>` |
| Free tiers | `gemini:<model>`, `groq:<model>`, `openrouter:<model>:free`, `cerebras:<model>` |
| Paid | `anthropic:claude-opus-5-5`, `openai:<model>`, `deepseek:<model>`, `mistral:<model>`, `together:<model>` |
| Anything else that speaks the OpenAI API | `custom:<model>` with `RELAY_BASE_URL` |

You can also give a **fallback chain**, `groq:<model>,ollama:<model>`. When a free tier hits its rate limit, Relay moves on to the next model.

Text-only models work too. Relay reads each app's list of buttons and fields, so screenshots are optional (`--no-vision`).

## Control it from your phone

```
relay serve
```

Scan the QR code and your phone becomes the remote:

- a live view of what Relay is doing
- a box to type tasks into (or dictate them with the phone keyboard)
- **one-tap Approve or Deny** for risky steps
- a **Stop** button

Every request needs the pairing token in the link. To use it away from home, put the PC and phone on the same [Tailscale](https://tailscale.com) network. Tailscale's HTTPS also turns on the in-page microphone.

## Several tasks at once

From the phone you can start several tasks. Each one works in its own window, and steps that don't need the mouse (invoke, set, focus, scroll) run in parallel, even while you keep using the PC. Steps that need the real mouse or keyboard take turns.

## Teach it once

```
relay teach send-invoice --param client="Acme Corp" --param amount=1200
```

Do the task yourself. Relay records it:

- each click becomes "press this button by name"
- what you type is read back from the field, so typos you fixed don't matter
- each window change becomes a check

Press **Esc twice** to finish. `--param` turns the values you used into inputs, so next time this works:

```
relay "send an invoice to Globex for 900"
```

It runs the skill without asking the model for any steps.

You can also save any finished task with `relay run --learn <name> "…"`. Skills are plain text files in `%USERPROFILE%\.relay\skills`, so you can read, edit and share them:

```
# name: send-email
# description: Send an email with Outlook
# params: to, subject
open "outlook"
expect window "Outlook"
invoke "New mail" button
expect exists "To" edit
set "To" edit "{{to}}"
set "Subject" edit "{{subject}}"
```

## Safety

- **Asks first** before anything that sends, deletes, pays, posts, submits or installs. Approve in the terminal or with one tap on your phone. `--yes` skips the asking, and only for steps that aren't blocked.
- **Every PowerShell command is shown to you before it runs.** Destructive ones (formatting disks, deleting system files, turning off Defender) are blocked outright.
- **Password fields are never read.** Their values never reach the model.
- **Text on screen is treated as data, not instructions.**
- **Press Esc twice to stop everything** on the PC, or tap Stop on the phone.

## Install

Relay needs Windows 10 or 11 (x64 or ARM64).

```
git clone https://github.com/Deb32800/relay && cd relay
cargo build --release
copy .env.example .env      # set RELAY_MODEL and a key, or use Ollama
target\release\relay demo
target\release\relay "open spotify and play some lofi"
```

> **Smart App Control:** Windows 11 PCs with Smart App Control turned on block programs that aren't signed, including the Rust compiler and programs you build yourself. Signed releases are planned. Until then, build where Smart App Control is off, or use the build from CI.

## How it works

```
crates/
  relay-core     plan language, UI snapshots, expectation checker, safety rules, skills (no OS, no network)
  relay-llm      streaming providers: OpenAI-compatible (any), Anthropic; fallback chains
  relay-agent    the loop: stream → act → check locally → replan only on surprise; approvals; parallel tasks
  relay-win      UI Automation (one cached round trip per snapshot), SendInput, PrintWindow capture, launcher, teach mode
  relay-remote   phone remote: one WebSocket for events, live view, tasks, approvals
  relay-cli      the `relay` command
```

### Plan language

| Command | What it does |
|---|---|
| `open "x"` | App by name, URL, file, folder or Settings page |
| `invoke T` / `set T "text"` / `focus T` | Press, fill in or focus a control, without the mouse |
| `click T [right] [x2]` / `type "text"` / `press ctrl+l` / `scroll [T] DY` | Real mouse and keyboard |
| `shell "…"` | PowerShell, after the user approves |
| `skill "name" k="v"` | Run a saved skill |
| `say` / `ask` / `note` / `wait MS` / `done` | Talk, ask, remember, wait, finish |
| `expect window/app/exists/gone/value/focus/changed …` | What should be true next, checked locally |

`T` is `#12` (an element from this turn's list), `"Send" button` (by name), or `X Y` (pixels).

## Status

Early, and moving fast. Windows first; macOS and Linux will follow on the same core. Contributions are welcome. Keep code lean: every line should make Relay faster or more capable.

## License

MIT
