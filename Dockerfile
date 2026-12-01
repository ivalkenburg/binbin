FROM --platform=$BUILDPLATFORM node:26.14.0-bookworm-slim AS frontend
WORKDIR /build
COPY frontend/package*.json ./
RUN npm ci
COPY frontend/ ./
ARG BINBIN_VERSION
RUN npm run build

FROM rust:1.99.1-bookworm AS backend
ARG TARGETARCH
ARG BINBIN_VERSION
WORKDIR /build
COPY backend/ ./
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,id=binbin-target-${TARGETARCH},target=/build/target \
    cargo build --release --locked && cp /build/target/release/binbin /usr/local/bin/binbin

FROM debian:bookworm-slim
RUN groupadd --gid 10001 binbin && useradd --uid 10001 --gid 10001 --no-create-home binbin \
    && install -d -o binbin -g binbin -m 0700 /data
COPY --from=backend /usr/local/bin/binbin /usr/local/bin/binbin
COPY --from=frontend /build/dist /app/frontend
USER 10001:10001
EXPOSE 8080
ENTRYPOINT ["/usr/local/bin/binbin"]
CMD ["serve"]
