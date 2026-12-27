FROM --platform=$BUILDPLATFORM node:26-trixie@sha256:92161bd46fb90ae229ff170d73c37f231bb152f52d2264b72b8ac5d00c760f21 AS web-deps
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

FROM --platform=$BUILDPLATFORM golang:1.27.5-trixie@sha256:9e90ede802d84ae4c908cea5ebd9751386bd5c925d94e51c45b38844341e4e50 AS go-build
WORKDIR /src
COPY go.mod go.sum ./
RUN --mount=type=cache,id=janusly-mod,target=/go/pkg/mod go mod download
COPY . .
RUN rm -rf internal/webdist/dist
COPY --from=web-build /src/web/dist/ internal/webdist/dist/
ARG TARGETOS=linux
ARG TARGETARCH
ARG JANUSLY_BUILD_COMMIT=0000000000000000000000000000000000000000
ARG JANUSLY_BUILD_TREE=0000000000000000000000000000000000000000
RUN --mount=type=cache,id=janusly-mod,target=/go/pkg/mod \
    --mount=type=cache,id=janusly-build,target=/root/.cache/go-build \
    CGO_ENABLED=0 GOOS=${TARGETOS} GOARCH=${TARGETARCH} go build -trimpath -buildvcs=false \
      -ldflags="-s -w -X github.com/johnny4young/janusly/internal/buildinfo.buildCommit=${JANUSLY_BUILD_COMMIT} -X github.com/johnny4young/janusly/internal/buildinfo.buildTree=${JANUSLY_BUILD_TREE}" \
      -o /out/janusly ./cmd/api

FROM gcr.io/distroless/static-debian13:nonroot@sha256:8ce6dd87e9823c5b48dcfb2c8604714ccb351ce59607327bcc4957448da279b5
ARG JANUSLY_BUILD_COMMIT=0000000000000000000000000000000000000000
ARG JANUSLY_BUILD_TREE=0000000000000000000000000000000000000000
LABEL org.opencontainers.image.title="Janusly" \
      org.opencontainers.image.description="AI operator for business workflows" \
      org.opencontainers.image.source="https://github.com/johnny4young/janusly" \
      org.opencontainers.image.revision="${JANUSLY_BUILD_COMMIT}" \
      io.janusly.source-tree="${JANUSLY_BUILD_TREE}"
COPY --from=go-build --chown=nonroot:nonroot /out/janusly /janusly
USER nonroot:nonroot
EXPOSE 3001
ENTRYPOINT ["/janusly"]
