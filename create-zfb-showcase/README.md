# create-zfb-showcase

This directory contains the Cloudflare Workers config for `create-zfb.takazudomodular.com`. CI builds the default `basic-blog` template with the candidate ZFB, verifies its HTML and 404 page, and injects the build banner.

CI runs `zfb-adapter-cloudflare package --assets-only` in the relevant mode, validates the complete Build Output v1 directory with a credential-free `cf deploy --prebuilt --dry-run`, and passes it to the preview-alias or production job. The project has no Worker entrypoint. Its public 404 and static files are served by Workers Static Assets.
