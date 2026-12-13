# Models.dev mirror

This Cloudflare Worker serves the [Models.dev](https://models.dev) catalogue at `https://models.agenkitty.com/api.json`. AGK downloads its model catalogue from this address by default.

Every 15 minutes, a cron trigger asks Models.dev whether the catalogue changed. The request sends the `ETag` of the stored copy, so an unchanged catalogue is not downloaded. A changed catalogue is stored in Workers KV in one entry, with its `ETag` in that entry's metadata. The body and its `ETag` therefore always match.

The Worker serves the catalogue unchanged, with the same `ETag`. A client that sends `If-None-Match` with the current `ETag` gets a `304` response. `/LICENSE` serves the Models.dev MIT licence, and the catalogue response links to it.

## Deploy

```sh
npm ci
npx wrangler login
npm run check    # wrangler deploy --dry-run
npm run deploy
```

`wrangler.jsonc` binds the `models-catalogue` KV namespace as `CATALOGUE`, routes the custom domain `models.agenkitty.com`, and sets the cron schedule.

## Test locally

```sh
npx wrangler dev --local --test-scheduled
curl "http://127.0.0.1:8787/__scheduled?cron=*/15+*+*+*+*"
curl -I http://127.0.0.1:8787/api.json
```

The local run uses simulated KV but fetches the real Models.dev catalogue.
