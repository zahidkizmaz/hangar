# A bay image hangar doesn't build: plain Alpine with the agent's tools.
# No dev.hangar.features label, so its bays use no packages and no Docker.
FROM alpine:3.25.0@sha256:69447917796609cfd4bc55d0e4989e311549510ca3c5ee4eb768e25dce5f78bc
# npm skips the install script that unpacks Claude Code's native binary.
RUN apk add --no-cache bash curl git nodejs npm ca-certificates && \
    npm install -g @anthropic-ai/claude-code && \
    node /usr/local/lib/node_modules/@anthropic-ai/claude-code/install.cjs
