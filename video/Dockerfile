FROM rust:1.95-bookworm AS build
WORKDIR /build
ENV CARGO_PROFILE_RELEASE_LTO=false CARGO_BUILD_JOBS=1
COPY Cargo.toml Cargo.lock ./
COPY src src
COPY public public
COPY video/storyboard.txt video/storyboard.schema.json video/
RUN cargo build --locked --release

FROM node:24-bookworm-slim AS cli
RUN npm install --global @openai/codex@0.172.0 && codex --version

FROM python:3.12-slim-bookworm
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates ffmpeg fonts-dejavu-core libgomp1 \
    && rm -rf /var/lib/apt/lists/*
RUN pip install --no-cache-dir faster-whisper==1.2.1 Pillow==12.0.0 \
    && python -c 'from faster_whisper.utils import download_model; download_model("base", output_dir="/app/speech-model")'
COPY --from=cli /usr/local/bin/node /usr/local/bin/node
COPY --from=cli /usr/local/lib/node_modules/@openai/codex /usr/local/lib/node_modules/@openai/codex
RUN ln -s ../lib/node_modules/@openai/codex/bin/codex.js /usr/local/bin/codex \
    && groupadd -g 10001 creative && useradd -m -u 10001 -g 10001 creative \
    && install -d -o creative -g creative -m 0700 /var/lib/creative-desk /var/lib/creative-desk/codex
COPY --from=build /build/target/release/pocket-codex /usr/local/bin/pocket-codex
COPY video/worker.py /app/worker.py
USER creative
ENV POCKET_DATA=/var/lib/creative-desk/data POCKET_CODEX_HOME=/var/lib/creative-desk/codex \
    POCKET_VIDEO_WORKER=/app/worker.py POCKET_BIND=127.0.0.1:8787 PYTHONUNBUFFERED=1
ENTRYPOINT ["pocket-codex"]
