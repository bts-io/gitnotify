# syntax=docker/dockerfile:1

# Build a static musl binary, so the final image needs no system libraries.
FROM rust:1-alpine AS build
RUN apk add --no-cache musl-dev
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY build.rs ./
COPY migrations ./migrations
COPY src ./src
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    cargo build --release --locked \
    && cp target/release/gitnotify /gitnotify

FROM scratch AS binary
COPY --from=build /gitnotify /gitnotify

FROM alpine:3
RUN addgroup -g 1000 app \
    && adduser -D -H -u 1000 -G app app \
    && mkdir -p /data \
    && chown -R app:app /data
COPY --from=binary /gitnotify /usr/local/bin/gitnotify
USER app
ENV DATABASE_URL=sqlite:///data/gitnotify.db
VOLUME ["/data"]
EXPOSE 8000
HEALTHCHECK --interval=30s --timeout=5s --start-period=10s \
    CMD wget -qO- http://127.0.0.1:8000/health >/dev/null || exit 1
CMD ["gitnotify"]
