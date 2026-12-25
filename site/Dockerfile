ARG NGINX_IMAGE=nginxinc/nginx-unprivileged:1.29-alpine@sha256:0c79d56aee561a1d81c63f00eee5fb5fe29279560cdc55e91425133104c7fbe6

FROM --platform=$BUILDPLATFORM ${NGINX_IMAGE} AS site
WORKDIR /tmp/site
COPY --chown=101:101 index.html styles.css app.js share.png ./
COPY --chown=101:101 assets/ assets/
RUN set -eu; \
    version() { \
        asset="$1"; \
        shift; \
        checksum=$(sha256sum "$asset"); \
        versioned="$asset?v=${checksum%% *}"; \
        sed -i -E "s|([\" ])${asset%.*}[.]${asset##*.}([\" ])|\\1$versioned\\2|g" "$@"; \
        grep -Fq "$versioned" "$1"; \
    }; \
    for font in assets/fonts/*/*.woff2; do version "$font" styles.css index.html; done; \
    for asset in styles.css app.js assets/*.*; do version "$asset" index.html; done

FROM ${NGINX_IMAGE}
COPY --chown=101:101 default.conf /etc/nginx/conf.d/default.conf
COPY --from=site --chown=101:101 /tmp/site/ /usr/share/nginx/html/
