# cross-control landing page

The marketing/landing page for cross-control, served at
**https://cross-control.adjoint.uk**.

It is a single self-contained static file — `index.html` with all CSS and JS
inline, no build step, no external requests (CSP-locked). Edit it directly.

## Hosting — Cloudflare Pages

The page is served from the Cloudflare Pages project `cross-control`
(a Direct Upload project; it is not Git-connected). It lives with the code so
it stays in sync with what actually ships (a feature PR updates the page in the
same change).

Deploys run from GitHub Actions: `.github/workflows/site.yml` uploads `site/`
(minus this README, plus the root `install.sh` and `install.ps1`) on every
push to `main` that touches them, and can be
run by hand from the Actions tab (**Website → Run workflow**). It needs two
repository secrets: `CLOUDFLARE_API_TOKEN` (a token with *Cloudflare Pages:
Edit*) and `CLOUDFLARE_ACCOUNT_ID`.

The custom domain `cross-control.adjoint.uk` is attached to the project, with a
proxied CNAME to `cross-control.pages.dev` on the adjoint.uk zone.

To deploy by hand, copy `install.sh` and `install.ps1` into a copy of `site/` and run
`npx wrangler pages deploy <that dir> --project-name=cross-control --branch=main`
with `CLOUDFLARE_API_TOKEN` and `CLOUDFLARE_ACCOUNT_ID` set.

## Files

- `index.html` — the page (edit here).
- `_headers` — Cloudflare Pages security + caching headers.
- `install.sh`, `install.ps1` are not here: the deploy copies them from the
  repo root, so `https://cross-control.adjoint.uk/install.sh` always matches
  main.
- `og.png` — 1200×630 social preview card (referenced from `index.html`'s
  `og:image` / `twitter:image`).
- `og.html` — source for the card. To regenerate `og.png` after editing it,
  screenshot it at 1200×630 with a headless browser, e.g.:

  ```js
  // node with playwright
  const { chromium } = require('playwright');
  const b = await chromium.launch();
  const p = await b.newPage({ viewport: { width: 1200, height: 630 }, colorScheme: 'dark' });
  await p.goto('file://' + require('path').resolve('site/og.html'));
  await p.screenshot({ path: 'site/og.png', clip: { x:0, y:0, width:1200, height:630 } });
  await b.close();
  ```
