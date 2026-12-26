# The Relay on workerd (ADR-0005). Build context: relay/.
#   docker build -t ottiri-relay -f docker/Dockerfile .
#   docker run -d -p 8080:8080 -v relay-data:/data -e RELAY_ORIGIN=wss://relay.example.com ottiri-relay
# Storage (one SQLite file per Ring) lives in /data, owned by the image's user 65532.

FROM node:22.23.2-bookworm-slim@sha256:48e4b67d85f87bd551df43704e24d252f56cc5f8e9718841aace50f19948f0f9 AS build
WORKDIR /relay
COPY package.json package-lock.json .npmrc ./
RUN npm ci
COPY tsconfig.json wrangler.jsonc ./
COPY src ./src
# The same bundle `wrangler deploy` uploads.
RUN npx wrangler deploy --dry-run --outdir dist
# The workerd binary wrangler runs (the exact version pinned in package.json), and an empty
# data directory to copy with the right owner.
RUN set -eu; \
    bin="$(ls node_modules/@cloudflare/workerd-linux-*/bin/workerd | head -n1)"; \
    mkdir -p /out/data; cp "$bin" /out/workerd; /out/workerd --version

FROM gcr.io/distroless/cc-debian12:nonroot@sha256:9dac0a79194e45a7da0158a9c6da57b217585af0786db3845d1f0ec1a0dd182f
COPY --from=build /out/workerd /workerd
COPY --from=build /relay/dist/index.js /relay/dist/index.js
COPY workerd/config.capnp /relay/workerd/config.capnp
COPY --from=build --chown=65532:65532 /out/data /data
USER 65532:65532
VOLUME /data
EXPOSE 8080
ENTRYPOINT ["/workerd", "serve", "/relay/workerd/config.capnp"]
