FROM node:26-trixie@sha256:92161bd46fb90ae229ff170d73c37f231bb152f52d2264b72b8ac5d00c760f21 AS web-deps
WORKDIR /src/web
# Node 25+ no longer bundles corepack; it fetches pnpm from packageManager, hash included.
RUN npm install -g corepack@0.36.0 && corepack enable
ENV COREPACK_ENABLE_DOWNLOAD_PROMPT=0
COPY web/package.json web/pnpm-lock.yaml ./
RUN --mount=type=cache,id=janusly-pnpm,target=/pnpm/store \
    pnpm config set store-dir /pnpm/store && pnpm install --frozen-lockfile

FROM web-deps AS web-build
COPY web/ ./
ARG JANUSLY_BUILD_ID
ARG VITE_SUPABASE_URL
ARG JANUSLY_WEB_SUPABASE_PUBLISHABLE
ARG VITE_DOCS_URL
RUN JANUSLY_BUILD_ID="${JANUSLY_BUILD_ID}" \
    VITE_SUPABASE_URL="${VITE_SUPABASE_URL}" \
    VITE_SUPABASE_ANON_KEY="${JANUSLY_WEB_SUPABASE_PUBLISHABLE}" \
    VITE_DOCS_URL="${VITE_DOCS_URL}" \
    pnpm build

FROM rust:1.101.0-trixie@sha256:5acc77a1b13f4770295cabb9bec92ad15fea1f773af2e468a26af954b2fb31be AS rust-build
WORKDIR /src
COPY rust/ ./rust/
COPY db/ ./db/
COPY assets/ ./assets/
COPY contract/ ./contract/
COPY --from=web-build /src/web/dist/ /src/web/dist/
ARG JANUSLY_BUILD_COMMIT=0000000000000000000000000000000000000000
ARG JANUSLY_BUILD_TREE=0000000000000000000000000000000000000000
ARG JANUSLY_BUILD_ID=local
RUN --mount=type=cache,id=janusly-cargo-registry,target=/usr/local/cargo/registry \
    --mount=type=cache,id=janusly-cargo-git,target=/usr/local/cargo/git \
    --mount=type=cache,id=janusly-cargo-target,target=/src/rust/target \
    JANUSLY_EMBED_WEB_DIST_DIR=/src/web/dist \
    JANUSLY_BUILD_COMMIT="${JANUSLY_BUILD_COMMIT}" \
    JANUSLY_BUILD_TREE="${JANUSLY_BUILD_TREE}" \
    JANUSLY_BUILD_ID="${JANUSLY_BUILD_ID}" \
    cargo build --manifest-path /src/rust/Cargo.toml --release --locked --bin janusly && \
    mkdir -p /out && cp /src/rust/target/release/janusly /out/janusly

FROM gcr.io/distroless/cc-debian13:nonroot@sha256:147226966a55b5d45e282d5c504872f2b0abcc2ef2a3a7eba44f8e175f872bdd
ARG JANUSLY_BUILD_COMMIT=0000000000000000000000000000000000000000
ARG JANUSLY_BUILD_TREE=0000000000000000000000000000000000000000
LABEL org.opencontainers.image.title="Janusly" \
      org.opencontainers.image.description="AI operator for business workflows" \
      org.opencontainers.image.source="https://github.com/johnny4young/janusly" \
      org.opencontainers.image.revision="${JANUSLY_BUILD_COMMIT}" \
      io.janusly.source-tree="${JANUSLY_BUILD_TREE}"
COPY --from=rust-build --chown=nonroot:nonroot /out/janusly /janusly
USER nonroot:nonroot
EXPOSE 3001
ENTRYPOINT ["/janusly"]
