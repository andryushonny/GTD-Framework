# GTD Framework

A self-hosted Telegram bot for **Getting Things Done**. Type anything, sort it with one tap, see what to do now.

- **One binary, one SQLite file.** No server, domain or database to set up. Runs on a laptop behind NAT or on a $3 VPS.
- **Nothing gets lost.** Every message is on disk before the bot answers ([how](#data-safety)).
- **Built for one thumb.** The whole menu is 3 buttons, and each decision is one tap.
- **The chat stays clean.** Only the last 10 messages stay. Older ones are deleted, and your items stay safe in the database.
- **Your own bot.** Put your token in `.env` and run. Anyone who writes to your bot gets their own separate lists.
- Rust, ~10 MB binary, ~15 MB RAM, no CPU use when idle.

## How it works

```mermaid
flowchart LR
    T([You type anything]) -->|saved instantly| I[📥 Inbox]
    I -->|one card per item,<br/>one tap| C{Clarify}
    C -->|✅ Done| D[Done]
    C -->|▶️ Next| N[Next]
    C -->|📅 Date| S[Calendar]
    C -->|⏳ Waiting| W[Waiting]
    C -->|💭 Someday| M[Someday]
    C -->|🗑| X[Trash]
    N --> NOW[▶️ Now]
    S -->|on its day| NOW
    NOW -->|✅ Done| D
    RV[[🔄 Weekly review]] -.-> I & N & W & M & S
```

GTD has five steps. Here is what you do at each one and what the bot does:

| GTD step | You | The bot |
|---|---|---|
| **1. Capture** | Type and send. No buttons. | Saves the text to 📥 Inbox, then replies `✓ Saved to Inbox`. |
| **2. Clarify** | Tap **📥 Inbox**. Decide each card. | Shows one item at a time. The card flips to the next item in place. |
| **3. Organize** | That same tap files it. | Moves the item to Next, Waiting, Someday or the Calendar. |
| **4. Reflect** | Tap **🔄 Review** when reminded. | Sunday 18:00: walks Inbox → Next → Waiting → Someday → Upcoming. |
| **5. Engage** | Tap **▶️ Now**, then a task, then ✅. | Lists what is due today and your next actions. Morning digest at 08:30. |

**Every button in the bot:**

```
Bottom menu (always visible)   [ 📥 Inbox ] [ ▶️ Now ] [ 🔄 Review ]

Inbox card                     [ ✅ Done ] [ ▶️ Next ] [ 📅 Date ]
                               [ ⏳ Waiting ] [ 💭 Someday ] [ 🗑 ]

📅 Date                        [ Today ] [ Tomorrow ] [ Monday ] [ +1 week ] [ 📆 Pick a date ]
then                           [ Once ] [ Daily ] [ Weekly ] [ Monthly ]

Task in Now                    [ ✅ Done ] [ 📅 Date ] [ 🗑 ]

Review card                    [ 👍 Keep ] [ ✅ Done ] [ 🗑 ] ... [ ⏭ Skip ]
```

How Clarify maps to GTD:

- Takes less than 2 minutes: do it now and tap ✅ Done.
- Someone else has to do it: ⏳ Waiting.
- Tied to a date: 📅 Date.
- Not now: 💭 Someday.
- Not needed: 🗑.
- Anything else: ▶️ Next.

**Repeating tasks** are a date plus a repeat (daily, weekly, monthly). When you tap ✅ on one, it moves to its next date and the completion is logged. Missed periods are skipped, so they don't pile up.

**Waiting** items older than 7 days show up in the morning digest as a reminder to follow up.

## Quick start

1. **Create a bot.** In Telegram, open [@BotFather](https://t.me/BotFather), send `/newbot` and copy the token.
2. **Get the program.** Download the archive for your system from [Releases](../../releases) and unpack it. Or build it yourself with `cargo build --release`; the binary is `target/release/gtd`.
3. **Set it up:**
   ```sh
   ./gtd init            # creates config.yaml, .env and gtd-data/
   ```
   Open `.env` and paste the token: `TELEGRAM_BOT_TOKEN=123456:ABC...`.
   In `config.yaml`, set `bot.timezone` (for example `Europe/Prague`).
4. **Run:**
   ```sh
   ./gtd run
   ```
   Open your bot in Telegram and send `/start`.

On Windows, use `gtd.exe` with the same commands.

## Running in the background

| Where | How |
|---|---|
| Windows, now | `start-hidden.ps1`: starts with no window. `stop.ps1` stops it. |
| Windows, always | `install-autostart.ps1` (as Administrator): starts with Windows and restarts if it ever exits. |
| Linux / macOS, now | `run-background.sh` (`nohup`). Stop it with `kill $(cat gtd.pid)`. |
| Linux server | `deploy/linux/gtd.service` (systemd, auto-restart). Install steps are inside the file. |
| Docker | `docker build -t gtd .` then `docker run -d --restart unless-stopped -v "$PWD/gtd:/data" -e TELEGRAM_BOT_TOKEN=... gtd` |

## Console

Run it in a terminal (`gtd run`) to see a live status block, redrawn in place every 5 seconds:

```
GTD Framework 0.0.2  @your_gtd_bot
● online   up 3h12m   errors 0

users      1
inbox      4
next       11
due today  3
waiting    2
upcoming   7
someday    9

backup     12m ago
last error -
updated    19:13:05   Ctrl+C to stop
```

While it runs in the background, use `gtd status` from any terminal:

```
GTD Framework 0.0.2
bot       running
database  ./gtd-data/gtd.db (schema v1, 84 KB)
users     1
lists     inbox 4 | next 11 | due 3 | waiting 2 | upcoming 7 | someday 9
backups   9 files, latest gtd-20261206-152106-108.db (84 KB, 12m ago)
```

| Command | What it does |
|---|---|
| `gtd init` | Creates `config.yaml`, `.env` and the data folder. Never overwrites existing files. |
| `gtd run` | Runs the bot. This is the default command. Ctrl+C stops it cleanly. |
| `gtd status` | Shows whether the bot runs, the size of each list and the latest backup. |
| `gtd backup [--out FILE]` | Makes a verified snapshot now. Safe while the bot runs. |
| `gtd restore FILE` | Replaces the database with a backup. The current database is saved first. |
| `gtd check` | Validates the config, the token and the database. |

All commands accept `--config path/to/config.yaml`.

## Data safety

- **A message is never lost or doubled.** The bot does not use a ready-made dispatcher, which marks a Telegram update as received before handling it. It runs its own polling loop and stores Telegram's update offset in SQLite **in the same transaction** as your new item. If the process dies at any moment, Telegram delivers the message again on restart. A unique index on the message ID drops the duplicate.
- **The reply comes after the commit.** If you see `✓ Saved to Inbox`, the item is on disk.
- **SQLite settings:** WAL journal, `synchronous=FULL` and foreign keys on. Every start runs `integrity_check`, and the bot refuses to run on a damaged file.
- **A rejected message is never dropped silently.** If a message is too long, or you send too fast, the bot tells you it was **NOT saved**.
- **Single instance.** A lock file stops two copies from using one data folder.
- **Deleted items can be recovered.** 🗑 moves an item to the trash, and it is purged only after `trash_retention_days` (30 by default).

### Backups

- A backup runs on start, every 6 hours, and on a clean stop.
- Each backup is a consistent snapshot of the live database (`VACUUM INTO`), checked with `integrity_check` before it is kept.
- Rotation keeps the 8 newest snapshots plus one per day for 14 days.
- The bot can send a snapshot to every admin in Telegram once a day. This is a free off-site copy. Set `bot.admin_user_ids` to turn it on.
- To restore: stop the bot, run `gtd restore gtd-data/backups/<file>.db`, then start it again.

### Moving to another computer or server

Everything is in one folder:

```
config.yaml   .env   gtd-data/ (gtd.db, backups/, logs/)
```

1. Stop the bot. Only one copy can poll a token at a time.
2. Copy the folder to the new machine, for example with `scp -r`. Or make one file with `gtd backup --out move.db`, copy it, and run `gtd restore move.db` on the new machine.
3. Run `gtd run` there.

## Configuration

`.env` holds only the token. Everything else is in `config.yaml`. Every setting is documented in [config.example.yaml](config.example.yaml). The main ones:

| Setting | Default | |
|---|---|---|
| `bot.timezone` | `UTC` | Decides what "today" is and when the reminders fire. |
| `bot.admin_user_ids` | `[]` | Who receives backup files. |
| `gtd.keep_chat_messages` | `10` | Messages left in the chat. Older ones are deleted. `0` turns this off. Telegram allows deleting only messages younger than 48 hours. |
| `gtd.morning_digest` | `08:30` | Daily list of what to do. `null` turns it off. |
| `gtd.weekly_review_day` / `_time` | `sun` / `18:00` | Weekly review reminder. |
| `gtd.waiting_followup_days` | `7` | When to flag Waiting items. |
| `limits.max_users` | `0` (unlimited) | Who can use your bot. |
| `limits.max_msgs_per_minute` | `30` | Per user, protects against spam. |
| `backup.interval_hours` | `6` | |
| `logging.level` / `console_level` | `info` / `warn` | Separate levels for the log file and the terminal. |
| `logging.log_content` | `false` | Logs contain IDs and actions, never your texts. |
| `network.proxy` | `null` | `socks5://...` or `http://...`, for when Telegram is blocked. |

Logs rotate daily into `gtd-data/logs/` and are kept for 14 days. The format can be `pretty` or `json`.

## Other users and privacy

Anyone who writes to your bot gets their own lists, fully separated by Telegram user ID. As the person running the bot, **you can read everyone's data**: it is all in your SQLite file, and the backups contain it all. Tell your users. Use `limits.max_users` to cap how many people can sign up.

## Architecture

```
src/
├─ main.rs        CLI: init | run | status | backup | restore | check
├─ config.rs      config.yaml + .env, validated at start
├─ gtd.rs         the model: lists, repeats, dates (pure functions + tests)
├─ db.rs          SQLite: schema migrations, every query, transactional capture
├─ backup.rs      snapshots, rotation, restore, single-instance lock
├─ scheduler.rs   digest, weekly review prompt, periodic backup, purge
├─ console.rs     live status block, `gtd status`
├─ logging.rs     rotating file + terminal logs
└─ bot/
   ├─ mod.rs      polling loop (offset in SQLite), message and button handlers
   └─ ui.rs       every screen and button (pure rendering)
```

One single-threaded async runtime runs everything, with one SQLite connection behind a mutex. The data model is a single `items` table: each item has a `status` (inbox, next, waiting, scheduled, someday, done or trash), an optional `due` date and an optional `recur` rule.

## License

Copyright © 2026 Andrey Lyapeikov.

Released under the **[GNU AGPL-3.0](LICENSE)**. You may use, change and share it, including commercially. If you run a modified version as a service for others, you must publish your changes under the AGPL.

For use outside the AGPL (closed-source products or services), ask for a commercial license by [opening an issue](../../issues).

Contributions are welcome: see [CONTRIBUTING.md](CONTRIBUTING.md). Pull requests require the [CLA](CLA.md).
