// Mirrors the Models.dev catalogue (https://models.dev/api.json, MIT) for AGK.
//
// A cron trigger asks Models.dev whether the catalogue changed, sending back
// the ETag of the stored copy; an unchanged catalogue costs no download. A
// changed one is stored in KV whole, with its ETag in the same entry's
// metadata, so the body and its ETag can never disagree. Requests for
// /api.json are answered from KV, with 304 for a client that already holds
// the current copy.

const UPSTREAM = "https://models.dev/api.json";
const KEY = "api.json";
// KV refuses values over 25 MiB; a larger catalogue is reported, not stored.
const KV_VALUE_LIMIT = 25 * 1024 * 1024;
const LICENSE = `The catalogue served here is Models.dev (https://models.dev), mirrored unchanged.

MIT License

Copyright (c) 2025 models.dev

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
`;

function log(event, fields = {}) {
  console.log(JSON.stringify({ event, ...fields }));
}

/** The stored copy's metadata, without reading its body. */
async function storedMetadata(env) {
  const { value, metadata } = await env.CATALOGUE.getWithMetadata(KEY, {
    type: "stream",
  });
  await value?.cancel();
  return value ? metadata : null;
}

/**
 * Ask Models.dev for a newer catalogue and store it.
 * @returns {Promise<"unchanged" | "stored">}
 */
async function refresh(env) {
  const stored = await storedMetadata(env);
  const headers = { "user-agent": "agenkitty-models-mirror" };
  if (stored?.upstreamEtag) {
    headers["if-none-match"] = stored.upstreamEtag;
  }
  const response = await fetch(UPSTREAM, { headers });
  if (response.status === 304) {
    await response.body?.cancel();
    log("refresh.unchanged", { etag: stored?.upstreamEtag });
    return "unchanged";
  }
  if (!response.ok) {
    await response.body?.cancel();
    throw new Error(`Models.dev answered HTTP ${response.status}`);
  }
  const type = response.headers.get("content-type") ?? "";
  if (!type.includes("json")) {
    await response.body?.cancel();
    throw new Error(`Models.dev sent ${type || "no content type"}, not JSON`);
  }
  const declared = Number(response.headers.get("content-length"));
  if (declared > KV_VALUE_LIMIT) {
    await response.body?.cancel();
    throw new Error(`the catalogue is ${declared} bytes, over the KV value limit`);
  }
  const body = await response.arrayBuffer();
  if (body.byteLength === 0 || body.byteLength > KV_VALUE_LIMIT) {
    throw new Error(`the catalogue is ${body.byteLength} bytes; not stored`);
  }
  // A catalogue is a JSON object: reject anything else without parsing it.
  const first = new Uint8Array(body, 0, Math.min(body.byteLength, 64)).find(
    (byte) => byte > 0x20,
  );
  if (first !== 0x7b) {
    throw new Error("the catalogue does not start with a JSON object");
  }
  const upstreamEtag = response.headers.get("etag");
  const metadata = {
    // Clients revalidate with this ETag; a new body always gets a new one.
    etag: upstreamEtag ?? `"mirror-${Date.now()}"`,
    upstreamEtag,
    fetchedAt: new Date().toISOString(),
    bytes: body.byteLength,
  };
  await env.CATALOGUE.put(KEY, body, { metadata });
  log("refresh.stored", metadata);
  return "stored";
}

/** Whether an If-None-Match header names `etag` (weak comparison). */
function matches(header, etag) {
  if (!header || !etag) return false;
  const opaque = (tag) => tag.trim().replace(/^W\//, "");
  return (
    header.trim() === "*" ||
    header.split(",").some((tag) => opaque(tag) === opaque(etag))
  );
}

async function serveCatalogue(request, env, ctx) {
  let { value, metadata } = await env.CATALOGUE.getWithMetadata(KEY, {
    type: "stream",
  });
  if (!value) {
    // Nothing stored yet: fill it now rather than wait for the cron.
    await refresh(env);
    ({ value, metadata } = await env.CATALOGUE.getWithMetadata(KEY, {
      type: "stream",
    }));
    if (!value) {
      return new Response("The catalogue is not available yet.\n", {
        status: 503,
        headers: { "retry-after": "60" },
      });
    }
  }
  const headers = {
    "content-type": "application/json; charset=utf-8",
    "cache-control": "public, max-age=0, must-revalidate",
    etag: metadata.etag,
    "last-modified": new Date(metadata.fetchedAt).toUTCString(),
    "access-control-allow-origin": "*",
    "x-catalogue-source": UPSTREAM,
    link: '</LICENSE>; rel="license"',
  };
  if (matches(request.headers.get("if-none-match"), metadata.etag)) {
    ctx.waitUntil(value.cancel());
    return new Response(null, { status: 304, headers });
  }
  if (request.method === "HEAD") {
    ctx.waitUntil(value.cancel());
    return new Response(null, { headers });
  }
  return new Response(value, { headers });
}

export default {
  async fetch(request, env, ctx) {
    if (request.method !== "GET" && request.method !== "HEAD") {
      return new Response("Method not allowed\n", {
        status: 405,
        headers: { allow: "GET, HEAD" },
      });
    }
    const { pathname } = new URL(request.url);
    try {
      switch (pathname) {
        case "/api.json":
          return await serveCatalogue(request, env, ctx);
        case "/LICENSE":
          return new Response(LICENSE, {
            headers: { "content-type": "text/plain; charset=utf-8" },
          });
        case "/":
          return new Response(
            "Models.dev catalogue mirror for AGK: GET /api.json (licence: /LICENSE)\n",
            { headers: { "content-type": "text/plain; charset=utf-8" } },
          );
        default:
          return new Response("Not found\n", { status: 404 });
      }
    } catch (error) {
      log("request.failed", { path: pathname, error: String(error) });
      return new Response("The catalogue is not available right now.\n", {
        status: 502,
      });
    }
  },

  async scheduled(controller, env, ctx) {
    try {
      await refresh(env);
    } catch (error) {
      log("refresh.failed", { cron: controller.cron, error: String(error) });
      throw error;
    }
  },
};
