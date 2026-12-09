# tyTel

A multi-group Telegram bot that replies with media from YouTube and Instagram links, written in Rust with [teloxide](https://github.com/teloxide/teloxide). One binary serves both roles: `tytel bot` long-polls Telegram, validates links, and queues jobs; `tytel worker` downloads with yt-dlp (or Telegram for `/compress` uploads), compresses with ffmpeg, uploads, and caches fetched-link results. All user-facing responses are in Persian.

## Features

- YouTube videos, Shorts, embeds and live-page URLs (live broadcasts are rejected), plus Instagram reels and video posts supported by yt-dlp. Instagram **photo posts and photo carousels are not supported yet**: yt-dlp is a video extractor and refuses them during extraction, so they receive a dedicated Persian reply instead of the generic error. Stories are accepted by the URL filter but need valid Instagram cookies and expire after 24 hours.
- **Per-link quality selection:** after sending a link, the sender picks **1080p, 720p, 480p or 360p** — or **audio only (MP3)**, on a button below the qualities — from an inline keyboard before anything is downloaded. Only the sender can pick, the prompt expires after `QUALITY_PROMPT_TTL_SECONDS` (default 10 minutes), a selection can be used only once, and each quality (audio included) is cached separately.
- Strict domain allowlist, URL normalization, `noplaylist`, a 10-minute default duration limit, and 1080p maximum video format.
- Redis queue, per-URL download locks, fixed-window per-user rate limiting (5 links/minute), and optional per-group limiting.
- SQLite cache keyed by normalized URL and quality, with Telegram `file_id` reuse.
- Per-group enable/disable and maximum duration settings.
- At most two retries after the initial attempt, with exponential backoff only for transient network, server, ffmpeg, or Telegram failures. Authentication, private/unavailable, restricted, unsupported, oversized, and permission failures stop immediately. Retries survive worker restarts: attempt counters live in Redis, and delayed retries are drained from a redis sorted set.
- Temporary files are removed on every exit path. yt-dlp writes only to a per-job mode-600 cookie copy; the mounted source stays read-only.
- A job that exceeds `JOB_TIMEOUT_SECONDS` is abandoned instead of blocking its worker slot, and a heartbeat file lets Compose detect a hung worker.
- Deno and `yt-dlp[default]` (including the JavaScript challenge solver) are installed in the worker image.
- Structured, sanitized JSON logs, actionable startup self-checks, and graceful bot/worker shutdown.

## Quick start with Docker Compose

### 1. Configure Telegram

1. Create a bot with [@BotFather](https://t.me/BotFather) and copy its token.
2. In BotFather, run `/setprivacy`, select the bot, and choose **Disable**. Group privacy must be disabled so the bot can see ordinary group messages containing links.
3. Add the bot to each group. It needs permission to read messages and send messages/videos/audio. Only group administrators can change tyTel settings.

### 2. Configure the application

```bash
cp .env.example .env
# Set BOT_TOKEN in .env. Create an empty cookie file even if cookies are not used.
touch cookies.txt
```

`cookies.txt`, `.env`, downloaded media, and the SQLite database are ignored by Git. Compose mounts the source read-only at `/app/cookies/cookies.txt`. For every job, the worker copies it into the job directory with mode 600 and gives that writable copy to yt-dlp; the existing job cleanup deletes it. Cookie contents and paths are redacted from logs.

The non-root container user is UID/GID `10001`. Make the bind-mounted file readable without making it writable by that user:

```bash
sudo chown 10001:10001 cookies.txt
sudo chmod 600 cookies.txt
```

For YouTube authentication, use a **separate Google account**, not your primary account. Open a Private/Incognito window, sign in to YouTube, visit `https://youtube.com/robots.txt`, then export a **Netscape-format** cookie file from that window to `./cookies.txt`. Close the Private window immediately after exporting. Set `PROXY_URL` if yt-dlp needs a proxy.

For Instagram, use a **separate Instagram account** the same way — do not use your personal account; Meta rate-limits and can challenge or restrict accounts that download. While the Private window is open, also sign in to Instagram, then export **one** Netscape file containing both sites' cookies: yt-dlp picks cookies per domain, so a single `cookies.txt` serves YouTube and Instagram together (if you export them separately, merge the two files' lines into one, keeping a single header line). The cookie that matters for Instagram is `sessionid` (with `ds_user_id` and `csrftoken` normally alongside it); the worker's startup self-check reports whether an Instagram `sessionid` is present in the mounted file, without logging its value. Anonymous reels often work without any cookies, but results vary by server IP, and stories or restricted content always need the session.

### 3. Start

```bash
docker compose up --build -d
docker compose logs -f bot worker
```

The image ships `yt-dlp[default]` in a virtualenv; the worker runs the equivalent of `yt-dlp -U` at startup and then once an hour, so extractor fixes arrive without a rebuild. Deno is copied into the image, so no separate Deno container or host installation is needed. At worker startup, JSON logs report the yt-dlp version, Deno/ffmpeg/ffprobe availability, and cookie-file header status; missing components produce warnings with fix hints but do not prevent startup. Stop with:

```bash
docker compose down
```

The `app-data` volume retains cache and group settings. Redis uses append-only persistence for queued jobs and counters.

## Group commands

| Command | Who | Effect |
|---|---|---|
| `/ctl on` / `/ctl off` | Group admins | Turn link processing on or off for the group. Bare `/ctl` shows the current state. |
| `/enable` | Group admins | Enable link processing (groups are enabled by default). |
| `/disable` | Group admins | Ignore links until re-enabled. |
| `/status` | Anyone in the group | Show the group's state and maximum duration. |
| `/status duration 300` | Group admins | Set maximum duration in seconds (30 up to the global limit). |
| `/compress` | Anyone in the group | Reply to a video with this command, or use it as the video's caption, to queue lossless remuxing and delivery. |

The bot registers these commands with Telegram at startup, so they appear when users type `/` in the composer. `/compress` also remains available while link processing is disabled. It stream-copies video/audio rather than re-encoding, so resolution and encoded quality are preserved exactly; this cannot guarantee a smaller file. If the file exceeds Telegram's API limit, the bot explains that the local Bot API is needed instead of silently lowering quality. Unknown or malformed commands are answered with «کامند یافت نشد!» and nothing else. While a group is off, only `/ctl`, `/enable`, `/status`, and `/compress` are answered, so the bot can always be turned back on.

Audio is no longer a group setting: it is a per-link choice in the quality prompt (the 🎵 button below the video qualities). Audio and each video quality use separate cache entries. A group's duration can lower, but not raise, the global `MAX_DURATION_SECONDS` safety limit. Groups that previously had audio-only enabled simply get the selection prompt like everyone else; the old `audio_only` database column, if present, is ignored.

## Configuration

All settings come from `.env`; see `.env.example`.

| Variable | Default | Description |
|---|---:|---|
| `BOT_TOKEN` | required | BotFather token. |
| `WORKER_CONCURRENCY` | `2` | Maximum concurrent jobs per worker process. |
| `USER_RATE_LIMIT` | `5` | Valid links per user per fixed clock minute. |
| `GROUP_RATE_LIMIT` | `0` | Links per group per minute; `0` disables this limit. |
| `MAX_DURATION_SECONDS` | `600` | Global maximum media duration. |
| `MAX_FILE_SIZE_MB` | automatic | Overrides the upload/output limit when set. |
| `LOCAL_BOT_API_URL` | empty | Local Bot API base URL; raises the default limit from 50 MB to 2000 MB. |
| `COOKIES_PATH` | `./cookies.txt` | Cookie file. In Compose this is the host path mounted read-only at `/app/cookies/cookies.txt`; outside Docker it is the path the worker copies from. |
| `PROXY_URL` | empty | Optional proxy passed directly to yt-dlp. |
| `ADMIN_CHAT_ID` | empty | Private chat/user ID for a cookie-expiry warning, rate limited to one message per hour. |
| `JOB_TIMEOUT_SECONDS` | `1800` | Maximum runtime of one job before it is abandoned and retried. |
| `REDIS_URL` | `redis://localhost:6379/0` | Redis used for the queue, locks, rate limits, and pending prompts. |
| `DATABASE_PATH` | `data/tytel.db` | SQLite file holding the `file_id` cache and group settings. |
| `TEMP_DIR` | `data/tmp` | Scratch directory for downloads and compressed copies. |
| `LOG_LEVEL` | `INFO` | Log verbosity for the structured JSON logs. |
| `QUALITY_PROMPT_TTL_SECONDS` | `600` | How long a video-quality prompt stays tappable before the link must be resent. |
| `DEDUP_LOCK_TIMEOUT_SECONDS` | `1800` | Redis lock lifetime for one normalized URL. |

With the hosted Telegram Bot API, files above 50 MB are compressed with ffmpeg. Audio is reduced to 96 kbps; oversized video is first re-encoded at the quality the user picked (so a 1080p pick stays 1080p at a fitting bitrate) and only then stepped down through the lower qualities if it still does not fit. Media that still exceeds the limit receives a Persian error instead of an upload attempt. Note this means a long 1080p video on the hosted API will often end up downscaled to fit 50 MB; use the local Bot API (2000 MB, below) when full 1080p delivery matters.

### Optional local Telegram Bot API (2 GB)

Set credentials from your Telegram API application and the local server URL in `.env`:

```dotenv
TELEGRAM_API_ID=123456
TELEGRAM_API_HASH=your_api_hash
LOCAL_BOT_API_URL=http://telegram-bot-api:8081
```

Start the optional profile:

```bash
docker compose --profile local-bot-api up --build -d
```

Use 2000 MB only with a local server started using `--local`, as in the supplied Compose file. Keep the API ID and hash secret.

In `--local` mode the server does not serve downloads over HTTP: `getFile` returns the absolute path of the file on the server's disk. The supplied Compose file therefore also mounts the `telegram-bot-api-data` volume read-only into the worker at the same path (`/var/lib/telegram-bot-api`), and the worker copies `/compress` uploads from there. If you run the local server outside Compose, make that directory readable by the worker at the same absolute path, or `/compress` downloads will fail at any file size.

Two details of the supplied Compose file matter here. First, the `aiogram/telegram-bot-api` image entrypoint builds the server command from environment variables and ignores Compose `command:` arguments, so local mode is enabled with `TELEGRAM_LOCAL=1` in the service environment — a `command: --local ...` line silently does nothing and the 20 MB download limit stays in effect. After starting the profile, `docker compose logs telegram-bot-api` should show `--local` in the echoed command line. Second, the server runs as uid/gid 101 and creates its directories `0750`, while the worker runs as uid 10001; the worker service therefore has `group_add: ["101"]` so it can traverse those directories and read the downloaded files.

## Running without Docker

A Rust toolchain (current stable), Deno, ffmpeg, ffprobe, and Redis are required. Deno must be on `PATH` for YouTube's JavaScript challenges; yt-dlp must be installed as `yt-dlp[default]` (or with `yt-dlp[default,curl-cffi]`) so the challenge solver is present.

```bash
cargo build --release
cp .env.example .env
# Set BOT_TOKEN and local paths such as REDIS_URL=redis://localhost:6379/0,
# DATABASE_PATH=./data/tytel.db, TEMP_DIR=./data/tmp and COOKIES_PATH=./cookies.txt.
./target/release/tytel bot
# In another shell, with the same environment:
./target/release/tytel worker
```

Run both roles from the same build; the binary picks its role from the first argument (`bot` is also the default). Outside Docker, the worker's hourly `yt-dlp -U` replaces the image rebuild, but the initial `yt-dlp` install is yours. Startup self-checks (yt-dlp version, Deno/ffmpeg/ffprobe availability, cookie-file header and Instagram `sessionid` presence) are logged by the worker; missing pieces produce warnings with fix hints rather than preventing startup.

## Troubleshooting

### Instagram photo posts get a "not supported" reply

That is expected for now. The post (or carousel) contains no video, and yt-dlp refuses it during extraction ("There is no video in this post"). Reels and video posts are unaffected. Photo/carousel support needs a separate image extractor and is planned separately.

### Instagram says login is required or asks for a checkpoint

Meta is rejecting the anonymous session or the current Instagram cookies. This is not retried, and the admin gets the same hourly cookie alert as for YouTube. Re-export cookies from a browser signed in to Instagram with the separate account (see above), replace `cookies.txt`, and recreate the worker. If the account itself was challenged or restricted in the Instagram app, clear the checkpoint there first — a challenged account keeps failing no matter how fresh the cookies are.

### Bot does not see links in a group

Open BotFather, run `/setprivacy`, select the bot, and choose **Disable**. Remove and re-add the bot if Telegram does not apply the changed privacy mode to an existing group. Also confirm that `/enable` has been run and that the bot can read group messages.

### `Sign in to confirm you're not a bot`

YouTube is rejecting the current anonymous/authenticated session. This is not retried. The group receives a generic temporary-service message; if `ADMIN_CHAT_ID` is set, the admin receives at most one private warning per hour that cookies may have expired. Re-export fresh Netscape cookies using the Private-window procedure above, replace `cookies.txt`, and recreate the worker. Cookie expiry can also appear as missing formats or repeated sign-in requirements.

### `No supported JavaScript runtime`

Deno is missing or not on the worker's `PATH`. Rebuild the supplied image so the `COPY --from=denoland/deno:bin` step runs, and ensure upgrades install `yt-dlp[default]`, not bare `yt-dlp`. Check the worker startup self-check. To inspect formats manually with a writable copy of the cookies:

```bash
docker compose exec worker sh -c \
  'cp "$COOKIES_PATH" /tmp/check-cookies.txt && chmod 600 /tmp/check-cookies.txt && yt-dlp --cookies /tmp/check-cookies.txt -v -F "https://www.youtube.com/watch?v=VIDEO_ID"; status=$?; rm -f /tmp/check-cookies.txt; exit $status'
```

The verbose yt-dlp output should list Deno among its JavaScript runtimes and show real formats.

### `does not look like a Netscape format cookies file`

The file has the wrong format, is empty, or does not begin with `# Netscape HTTP Cookie File` or `# HTTP Cookie File`. Export actual browser cookies in Netscape format rather than copying JSON or a browser's internal SQLite database. Check the startup cookie warning, then fix the export and file permissions.

### Read-only cookie errors or permission failures

Do not remove `:ro` from the Compose mount. Current workers never give the mounted source to yt-dlp; they use a per-job writable copy. Ensure the source is readable by UID `10001`, `/data` is writable, and rebuild/recreate both services. Permission and read-only filesystem errors are deliberately not retried.

## Tests

No additional test framework is required:

```bash
cargo test --all-targets
cargo clippy --all-targets -- -D warnings
cargo fmt --all -- --check
```

CI runs exactly those three commands. The tests cover YouTube/Instagram extraction and normalization, domain rejection, duration/playlist limits, read-only cookie copying and cleanup, log sanitization, retry classification (including Instagram photo-post, checkpoint, and rate-limit messages), startup self-checks (including the Instagram session-cookie check), admin alerts, SQLite cache and group settings, worker cache hits, user/group rate limiting, the queue's JSON contract and Redis key layout, and video quality selection (quality parsing and format selection, one-shot pending prompts, and quality callbacks). Live Telegram and media-site integration require valid credentials, ffmpeg, network access to those services, and are therefore not part of the unit suite.

## Architecture

```text
Telegram groups -> `tytel bot` (long polling, teloxide)
                      | validate, settings, rate limit, quality prompt
                      v
                    Redis <---- per-URL locks / attempt counters / pending quality picks
                      |
                      v
                `tytel worker` -> yt-dlp -> ffmpeg (if needed) -> Telegram
                      |                                      |
                      +---------- SQLite file_id cache <-----+
```

Only the worker calls yt-dlp or ffmpeg; the bot never downloads media. Jobs travel as JSON on a Redis list, and the bot can optionally wait for Redis to persist the queue before acknowledging a link (a save barrier backed by `BGSAVE` and `INFO rdb_last_save_time`), so a Redis restart does not silently drop accepted links. The code is split the same way: `src/bot/` and `src/worker/` share `src/cache.rs`, `src/config.rs`, `src/errors.rs`, `src/pending.rs`, `src/rate_limit.rs`, `src/redis_client.rs`, `src/redis_durability.rs`, `src/sanitize.rs`, `src/telegram.rs`, and `src/url_utils.rs`.
