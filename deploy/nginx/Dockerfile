# syntax=docker/dockerfile:1.7
#
# Lagrange v2 nginx edge image: Vite SPA static assets built from apps/web and
# served by the non-root nginx-unprivileged image.
#
# Build from the repository root:
#   docker build -f deploy/nginx/Dockerfile .

# Pinned by digest: node:24.13.1-alpine (matches the Node 24 builder line).
FROM node@sha256:4f696fbf39f383c1e486030ba6b289a5d9af541642fc78ab197e584a113b9c03 AS web-builder

WORKDIR /app

# Install from the lockfile first so dependency layers cache independently of
# source changes. package-lock.json is required by npm ci.
COPY apps/web/package.json apps/web/package-lock.json ./
RUN npm ci

COPY apps/web/ ./
RUN npm run build

# Pinned by digest: nginxinc/nginx-unprivileged:1.28-alpine.
FROM nginxinc/nginx-unprivileged@sha256:7377697a821c131a924a7105fafbe7414db4e9fcc77a6f08f776f33f141ec3f8 AS runtime

COPY deploy/nginx/nginx.conf /etc/nginx/nginx.conf
COPY --from=web-builder /app/dist /usr/share/nginx/html

# 8443 is the TLS listener published as host 443; 8080 is internal-only
# (healthcheck and plain-HTTP -> HTTPS redirect).
EXPOSE 8443 8080
