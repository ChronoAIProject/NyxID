# ── Stage 1: Build ────────────────────────────────────────────────────────────
# NOTE: this image is built with the *repo root* as the Docker context
# (see .github/workflows/publish-images.yml), not the frontend/ dir. The
# frontend's vite `nyxid-docs-sync` plugin reads the public docs source at
# `../docs/site` (repo root) during `vite build` and its publish-gate fails
# the build if that tree is absent — so the docs must be present alongside
# the frontend at build time, which a frontend/-only context cannot provide.
FROM node:22.23.2-alpine AS builder

WORKDIR /build/frontend

COPY frontend/package.json frontend/package-lock.json ./
RUN npm ci

COPY frontend/ ./
COPY shared/ /build/shared/

# Public docs site source. The docs-sync plugin resolves it relative to the
# frontend dir (`../docs/site`), so it must land at /build/docs/site.
COPY docs/ /build/docs/
COPY cli/resources/machine-container/seccomp.json /build/cli/resources/machine-container/seccomp.json

# Telemetry config (DSN, host, share-back flag) is fetched at runtime
# from the backend's /api/v1/public/config endpoint — no build-time
# env vars needed for telemetry. Rotation = edit .env.production,
# restart backend, done.

ARG NYXID_GIT_HASH
ARG CRASH_ARTIFACT_ID
ENV CRASH_ARTIFACT_ID=${CRASH_ARTIFACT_ID}
ARG SOURCE_DATE_EPOCH
ARG VITE_MOBILE_APP_URL
ARG VITE_WEBSITE_TEMPLATE_APP_ORIGIN
ARG VITE_WEBSITE_TEMPLATE_API_ORIGIN
ARG VITE_WEBSITE_BLOG_MENU_ENABLED=false
ARG CMS_BLOG_BASE_URL
ARG CMS_BLOG_WEBSITE_ID
ARG CMS_BLOG_EXPECTED_REVISION
ARG NYXID_PUBLIC_ORIGIN
ENV SOURCE_COMMIT=${NYXID_GIT_HASH}
ENV SOURCE_DATE_EPOCH=${SOURCE_DATE_EPOCH}

COPY tools/crash-artifacts/ /build/tools/crash-artifacts/
# Optional JSON secret: build-only CRASH_ARTIFACTS_SENTRY_* configuration.
RUN --mount=type=secret,id=crash_artifacts_sentry \
    if [ -s /run/secrets/crash_artifacts_sentry ]; then npm ci --prefix /build/tools/crash-artifacts; fi \
    && if [ -n "$CMS_BLOG_BASE_URL$CMS_BLOG_WEBSITE_ID$CMS_BLOG_EXPECTED_REVISION" ]; then \
         test -n "$CMS_BLOG_BASE_URL" && test -n "$CMS_BLOG_WEBSITE_ID" && test -n "$CMS_BLOG_EXPECTED_REVISION" \
         && node scripts/cms-blog-sync.mjs \
         && export CMS_BLOG_SNAPSHOT_FILE=/build/frontend/.cms-blog/current/cms-blog.json VITE_WEBSITE_BLOG_MENU_ENABLED=true; \
       fi \
    && node /build/tools/crash-artifacts/build-web.mjs \
    && if [ -n "$CMS_BLOG_BASE_URL" ]; then node scripts/cms-blog-sync.mjs --check-current; fi

# ── Stage 2: Runtime ─────────────────────────────────────────────────────────
FROM nginxinc/nginx-unprivileged:1.27-alpine

# Copy the built SPA
COPY --from=builder /build/frontend/dist /usr/share/nginx/html
COPY --from=builder /build/frontend/dist/public-routing-maps.conf /etc/nginx/public-routing-maps.conf
COPY --from=builder /build/frontend/dist/public-routing.conf /etc/nginx/public-routing.conf

COPY --from=builder /build/frontend/dist/legal-cache.conf /etc/nginx/legal-cache.conf

# The renderer validates origin-only inputs and emits complete nginx 1.27
# policies. No environment value is substituted as an nginx/header fragment.
USER root
RUN apk add --no-cache python3 \
    && mkdir -p /etc/nginx/nyxid/generated \
    && chown 101:101 /etc/nginx/nyxid/generated
COPY frontend/nginx.conf.template /etc/nginx/nyxid/default.conf.template
COPY frontend/scripts/render-nginx.py /etc/nginx/nyxid/render-nginx.py
COPY frontend/scripts/frontend-readiness.py /etc/nginx/nyxid/frontend-readiness.py
RUN python3 /etc/nginx/nyxid/frontend-readiness.py --inventory
COPY --chmod=755 frontend/scripts/nginx-policy-entrypoint.sh /docker-entrypoint.d/40-nyxid-policy.sh
COPY frontend/nginx-default.conf /etc/nginx/conf.d/default.conf
USER 101

ENV BACKEND_URL=http://backend:3001
ENV NYXID_PUBLIC_ORIGIN=http://localhost:8080

EXPOSE 8080
