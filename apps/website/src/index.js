// Serves the static site, sends www.agentscreen.app to the apex and plain http to https,
// redirects /download to the latest notarized DMG, and answers byte ranges for the films, which Safari needs to play MP4.
// A /media/, /styles.css or /analytics.js URL with ?v= names one version of the file
// (scripts/version-media.mjs writes them), so browsers may keep it for a year.
// /blog and /blog/<slug> redirect to their slash form, and /blog/rss.xml is served as RSS.
// /ingest/ forwards the site's cookie-free analytics to PostHog's EU region (public/analytics.js).
const LATEST = "0.1.54";
const LATEST_DMG = `https://github.com/Fanzzzd/agent-screen/releases/download/v${LATEST}/AgentScreen-${LATEST}.dmg`;
const VERSIONED = "public, max-age=31536000, immutable";
const DAY_CACHE = "public, max-age=86400";
const VERSIONED_FILES = new Set(["/styles.css", "/analytics.js", "/og.png"]);
const DAY_CACHED_FILES = new Set([
  "/logo.svg",
  "/logo-dark.svg",
  "/favicon.ico",
  "/favicon-64.png",
  "/apple-touch-icon.png",
]);
const GUIDE_SLUGS = new Set([
  "/mcp-clients",
  "/claude-code",
  "/codex",
  "/phone-screens",
  "/autonomy",
  "/virtual-display",
]);
// A blog post's path without its slash; /blog/rss.xml has a dot, so it never matches.
const BLOG_POST = /^\/blog\/[a-z0-9]+(?:-[a-z0-9]+)*$/;
const RSS = "/blog/rss.xml";
const POSTHOG_API = "eu.i.posthog.com";
const POSTHOG_ASSETS = "eu-assets.i.posthog.com";

// Every answer, redirects and 404s included, carries these.
const SAFE_HEADERS = {
  "strict-transport-security": "max-age=31536000; includeSubDomains",
  "x-content-type-options": "nosniff",
  "referrer-policy": "strict-origin-when-cross-origin",
};

export default {
  async fetch(request, env, ctx) {
    const url = new URL(request.url);
    const onWww = url.hostname === "www.agentscreen.app";
    // Cloudflare's edge reports the visitor's scheme here; wrangler dev doesn't.
    const plainHttp = (request.headers.get("cf-visitor") || "").includes('"http"');
    if (onWww || plainHttp) {
      url.hostname = "agentscreen.app";
      url.protocol = "https:";
      return finish(Response.redirect(url.toString(), 301));
    }
    if (url.pathname === "/index.html") {
      url.pathname = "/";
      return finish(Response.redirect(url.toString(), 301));
    }
    if (GUIDE_SLUGS.has(url.pathname) || url.pathname === "/blog" || BLOG_POST.test(url.pathname)) {
      url.pathname = `${url.pathname}/`;
      return finish(Response.redirect(url.toString(), 301));
    }
    if (url.pathname === "/404" || url.pathname === "/404.html") {
      const notFoundUrl = new URL("/404.html", url.origin);
      const page = await env.ASSETS.fetch(new Request(notFoundUrl.toString(), { method: request.method }));
      return finish(new Response(page.body, { status: 404, headers: page.headers }));
    }
    if (url.pathname === "/download" || url.pathname === "/download/") {
      if (request.method !== "GET" && request.method !== "HEAD") {
        return finish(new Response(null, { status: 405, headers: { allow: "GET, HEAD" } }));
      }
      return finish(
        new Response(null, {
          status: 302,
          headers: {
            location: LATEST_DMG,
            "cache-control": "no-store",
            "x-robots-tag": "noindex",
          },
        }),
      );
    }
    if (url.pathname === "/ingest" || url.pathname.startsWith("/ingest/")) return ingest(request, url, ctx);
    const versioned = url.searchParams.has("v");
    if (!url.pathname.startsWith("/media/")) {
      const res = await env.ASSETS.fetch(request);
      const cache = versioned && VERSIONED_FILES.has(url.pathname)
        ? VERSIONED
        : DAY_CACHED_FILES.has(url.pathname)
          ? DAY_CACHE
          : null;
      const out = finish(res, cache);
      if (url.pathname === RSS && res.status === 200) out.headers.set("content-type", "application/rss+xml; charset=utf-8");
      return out;
    }
    const range = request.headers.get("range");
    // Ask for the whole file, but keep the revalidation headers so a repeat visit gets a 304.
    const ask = new Headers(request.headers);
    ask.delete("range");
    const full = await env.ASSETS.fetch(new Request(request.url, { method: request.method, headers: ask }));
    // A revalidated copy stays kept for a year, as the first answer said.
    if (full.status !== 200) return finish(full, versioned && full.status === 304 ? VERSIONED : null);
    const headers = new Headers(full.headers);
    headers.set("accept-ranges", "bytes");
    const mediaCache = versioned ? VERSIONED : null;
    if (!range || request.method === "HEAD") return finish(new Response(full.body, { status: 200, headers }), mediaCache);
    return finish(byteRange(await full.arrayBuffer(), range, headers), mediaCache);
  },
};

// PostHog's script and remote config come from its asset host and are kept in the edge cache.
// Everything else (events, flags) goes to its API host with the visitor's IP in X-Forwarded-For,
// which cookieless mode hashes server-side to tell visitors apart, and never with a cookie.
async function ingest(request, url, ctx) {
  const path = url.pathname.slice("/ingest".length) || "/";
  const pathWithParams = path + url.search;
  if (path.startsWith("/static/") || path.startsWith("/array/")) {
    const cache = typeof caches !== "undefined" ? caches.default : undefined;
    const cacheable = cache && request.method === "GET";
    if (cacheable) {
      const hit = await cache.match(request).catch(() => undefined);
      if (hit) return ingestFinish(hit);
    }
    // GET and HEAD ask for the file; any other method (a CORS preflight, a POST) goes on as sent, minus the cookie.
    const plain = request.method === "GET" || request.method === "HEAD";
    let init;
    if (plain) {
      init = {
        method: request.method,
        headers: { host: POSTHOG_ASSETS, "accept-encoding": request.headers.get("accept-encoding") || "gzip, br" },
      };
    } else {
      const assetHeaders = new Headers(request.headers);
      assetHeaders.delete("cookie");
      assetHeaders.set("host", POSTHOG_ASSETS);
      init = { method: request.method, headers: assetHeaders, body: await request.arrayBuffer(), redirect: "manual" };
    }
    const originRes = await fetch(`https://${POSTHOG_ASSETS}${pathWithParams}`, init);
    const res = new Response(originRes.body, { status: originRes.status, headers: new Headers(originRes.headers) });
    res.headers.set("x-content-type-options", "nosniff");
    if (cacheable && originRes.status === 200) ctx?.waitUntil(cache.put(request, res.clone()).catch(() => {}));
    return ingestFinish(res);
  }
  const originHeaders = new Headers(request.headers);
  originHeaders.delete("cookie");
  originHeaders.set("host", POSTHOG_API);
  const clientIp = request.headers.get("cf-connecting-ip");
  if (clientIp) originHeaders.set("x-forwarded-for", clientIp);
  const hasBody = request.method !== "GET" && request.method !== "HEAD";
  const originRes = await fetch(`https://${POSTHOG_API}${pathWithParams}`, {
    method: request.method,
    headers: originHeaders,
    body: hasBody ? await request.arrayBuffer() : null,
    redirect: "manual",
  });
  return ingestFinish(originRes);
}

// The proxy's answers carry the safe headers, drop any cookie PostHog might set, and stay out of search.
function ingestFinish(res) {
  const out = finish(res);
  out.headers.delete("set-cookie");
  out.headers.set("x-robots-tag", "noindex");
  return out;
}

// Copies the answer with safe headers, UTF-8 charset on text/XML responses, noindex on 404, and optional caching.
function finish(res, cacheControl = null) {
  const headers = new Headers(res.headers);
  for (const [name, value] of Object.entries(SAFE_HEADERS)) headers.set(name, value);
  const ct = headers.get("content-type");
  if (ct && !/charset=/i.test(ct) && /^(text\/(html|plain|markdown)|application\/xml)\b/i.test(ct.trim())) {
    headers.set("content-type", `${ct.trim()}; charset=utf-8`);
  }
  if (res.status === 404) headers.set("x-robots-tag", "noindex");
  if (cacheControl && [200, 206, 304].includes(res.status)) headers.set("cache-control", cacheControl);
  return new Response(res.body, { status: res.status, statusText: res.statusText, headers });
}

// One range of the form bytes=a-b, a- or -n; anything else gets the whole file.
function byteRange(body, range, headers) {
  const size = body.byteLength;
  const m = /^bytes=(\d*)-(\d*)$/.exec(range.trim());
  if (!m || (m[1] === "" && m[2] === "")) return new Response(body, { status: 200, headers });
  let start, end;
  if (m[1] === "") {
    start = Math.max(0, size - Number(m[2]));
    end = size - 1;
  } else {
    start = Number(m[1]);
    end = m[2] === "" ? size - 1 : Math.min(Number(m[2]), size - 1);
  }
  if (start >= size || start > end) {
    headers.set("content-range", `bytes */${size}`);
    return new Response(null, { status: 416, headers });
  }
  headers.set("content-range", `bytes ${start}-${end}/${size}`);
  headers.set("content-length", String(end - start + 1));
  return new Response(body.slice(start, end + 1), { status: 206, headers });
}
