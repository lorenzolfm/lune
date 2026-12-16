ARG NGINX_IMAGE=nginxinc/nginx-unprivileged:1.29-alpine@sha256:0c79d56aee561a1d81c63f00eee5fb5fe29279560cdc55e91425133104c7fbe6

FROM --platform=$BUILDPLATFORM ${NGINX_IMAGE} AS site
WORKDIR /tmp/site
COPY --chown=101:101 index.html styles.css app.js ./
COPY --chown=101:101 assets/ assets/
RUN set -eu; \
    for asset in styles.css app.js assets/icon.svg assets/lune.png \
        assets/lune-700.webp assets/lune-980.webp assets/lune.webp; do \
        checksum=$(sha256sum "$asset"); \
        versioned="$asset?v=${checksum%% *}"; \
        sed -i -E "s|([\" ])${asset%.*}[.]${asset##*.}([\" ])|\\1$versioned\\2|g" index.html; \
        grep -Fq "$versioned" index.html; \
    done

FROM ${NGINX_IMAGE}
COPY --chown=101:101 default.conf /etc/nginx/conf.d/default.conf
COPY --from=site --chown=101:101 /tmp/site/ /usr/share/nginx/html/
