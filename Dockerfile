# syntax=docker/dockerfile:1

FROM debian:bookworm AS builder

RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates \
    clang \
    curl \
    git \
    libfontconfig1-dev \
    libfreetype6-dev \
    xz-utils \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /app

COPY workspace.blood ./
RUN curl -fsSLO https://github.com/anomalyco/blood/raw/HEAD/tools/install/install.sh \
    && sh install.sh --version "$(sed -n 's/.*toolchain: "\(.*\)"/\1/p' workspace.blood)" \
    && rm install.sh

COPY . .
RUN scripts/build.sh

FROM debian:bookworm-slim AS runtime

RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates \
    curl \
    fontconfig \
    fonts-dejavu-core \
    fonts-liberation \
    fonts-noto-core \
    libfontconfig1 \
    libfreetype6 \
    libstdc++6 \
    && fc-cache -f \
    && rm -rf /var/lib/apt/lists/*

RUN groupadd --gid 1000 canvas \
    && useradd --uid 1000 --gid 1000 --home-dir /data --shell /usr/sbin/nologin --create-home canvas \
    && mkdir -p /data/.canvas-data \
    && chown -R canvas:canvas /data

COPY --from=builder /app/target/release/napkin /usr/local/bin/napkin

USER canvas
WORKDIR /data

ENV NAPKIN_HOST=0.0.0.0 \
    NAPKIN_PORT=4318 \
    NAPKIN_DATA_DIR=/data/.canvas-data \
    NAPKIN_PROJECT=default

VOLUME ["/data"]
EXPOSE 4318

HEALTHCHECK --interval=30s --timeout=5s --start-period=10s --retries=3 \
    CMD curl -fsS "http://127.0.0.1:${NAPKIN_PORT}/health" || exit 1

ENTRYPOINT ["/usr/local/bin/napkin", "serve", "/data"]
