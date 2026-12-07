# syntax=docker/dockerfile:1

# --- build stage: compile the single Rust binary -----------------------
FROM rust:1-slim-bookworm AS build

# rusqlite's bundled SQLite is C, so a C compiler is required; the
# final image does not need it.
RUN apt-get update \
    && apt-get install -y --no-install-recommends gcc libc6-dev \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /src
COPY Cargo.toml Cargo.lock ./
# Warm the dependency cache layer separately from the sources.
RUN mkdir -p src \
    && echo 'fn main() {}' > src/main.rs \
    && echo '' > src/lib.rs \
    && cargo build --release --locked 2>/dev/null || true \
    && rm -rf src
COPY src ./src
RUN touch src/main.rs src/lib.rs && cargo build --release --locked

# --- runtime stage ------------------------------------------------------
FROM python:3.12-slim-bookworm

COPY --from=denoland/deno:bin /deno /usr/local/bin/deno
COPY --from=build /src/target/release/tytel /usr/local/bin/tytel

RUN apt-get update \
    && apt-get install -y --no-install-recommends ffmpeg \
    && rm -rf /var/lib/apt/lists/* \
    && python -m venv /opt/venv \
    && /opt/venv/bin/pip install --no-cache-dir --upgrade pip \
    && /opt/venv/bin/pip install --no-cache-dir "yt-dlp[default]>=2024.10.22"

ENV PATH="/opt/venv/bin:$PATH" \
    PYTHONUNBUFFERED=1 \
    PYTHONDONTWRITEBYTECODE=1

WORKDIR /app
RUN useradd --create-home --uid 10001 app \
    && mkdir -p /data/tmp /app/cookies \
    && touch /app/cookies/cookies.txt \
    && chown -R app:app /opt/venv /data /app

USER app
# Compose overrides the argument per service: `bot` or `worker`.
CMD ["tytel", "bot"]
