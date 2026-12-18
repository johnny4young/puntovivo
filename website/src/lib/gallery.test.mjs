import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { existsSync, mkdtempSync, readdirSync, readFileSync, rmSync, statSync } from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';
import { ROUTES } from './routeMeta.js';
import { WAITLIST_ENDPOINT } from './waitlist.js';

const website = fileURLToPath(new URL('../../', import.meta.url));
const shots = ['dashboard', 'pos', 'catalogo', 'cierre-dia', 'fiscal', 'equipo'];
const docsRoutes = ROUTES.filter(route => route === '/docs' || route.startsWith('/docs/'));

test('direct image documents have a conventional favicon without a browser 404', () => {
  // The ICO wraps a 32px PNG rendered from the existing public/favicon.svg.
  // Browsers opening a WebP directly cannot read the landing's SVG icon link.
  const icon = readFileSync(path.join(website, 'public/favicon.ico'));
  assert.equal(icon.readUInt16LE(0), 0);
  assert.equal(icon.readUInt16LE(2), 1);
  assert.equal(icon.readUInt16LE(4), 1);
  assert.equal(icon.readUInt32LE(14) + icon.readUInt32LE(18), icon.length);
  assert.equal(icon.subarray(22, 30).toString('hex'), '89504e470d0a1a0a');
});

test('self-hosted web fonts ship with SIL OFL-1.1 license notices and valid woff2 headers', () => {
  const fontsDir = path.join(website, 'src/assets/fonts');
  // Lives in public/ so the deployed site serves the licence next to the fonts.
  const license = readFileSync(path.join(website, 'public/fonts/OFL-LICENSES.txt'), 'utf8');
  assert.match(license, /SIL OPEN FONT LICENSE Version 1\.1/);
  assert.match(license, /PREAMBLE/);
  assert.match(license, /DISCLAIMER/);
  assert.match(license, /Inter/);
  assert.match(license, /Source Serif 4/);
  assert.match(license, /JetBrains Mono/);

  const woff2Files = readdirSync(fontsDir).filter(name => name.endsWith('.woff2'));
  assert.equal(woff2Files.length, 8);
  for (const file of woff2Files) {
    const buf = readFileSync(path.join(fontsDir, file));
    assert.equal(buf.subarray(0, 4).toString('ascii'), 'wOF2', `${file} must be valid woff2`);
  }
});

// Exercise the actual Astro component and BASE_URL replacement, not a second
// implementation of the URL helper that could pass while the gallery breaks.
for (const base of ['/', '/puntovivo', '/puntovivo/']) {
  test(`built gallery and docs hub preserve assets and links under ${base}`, () => {
    const output = mkdtempSync(path.join(os.tmpdir(), 'puntovivo-gallery-'));
    try {
      execFileSync(
        process.execPath,
        [path.join(website, 'node_modules/astro/bin/astro.mjs'), 'build', '--outDir', output],
        {
          cwd: website,
          env: { ...process.env, SITE_BASE_PATH: base, ASTRO_TELEMETRY_DISABLED: '1' },
          timeout: 120_000,
          stdio: 'pipe',
        }
      );

      const prefix = base.replace(/\/$/, '');
      const rssPath = path.join(output, 'rss.xml');
      assert.ok(existsSync(rssPath), `rss.xml must be emitted under ${base}`);
      const rssXml = readFileSync(rssPath, 'utf8');
      assert.ok(rssXml.startsWith('<?xml version="1.0" encoding="UTF-8"?>'));
      assert.ok(
        rssXml.includes('<atom:link rel="self" href="https://puntovivo.app/rss.xml"'),
        'rss.xml must declare canonical atom:link self URL'
      );
      assert.match(
        rssXml,
        /<pubDate>[A-Z][a-z]{2}, \d{2} [A-Z][a-z]{2} \d{4} 00:00:00 GMT<\/pubDate>/
      );
      assert.match(rssXml, /<item>[\s\S]*?<title>Puntovivo v\d+\.\d+\.\d+<\/title>/);

      const astroAssets = readdirSync(path.join(output, '_astro'));
      const baseCss = astroAssets.find(name => /^Base\.[^.]+\.css$/.test(name));
      assert.ok(baseCss, 'expected shared Base.*.css bundle');
      assert.ok(
        statSync(path.join(output, '_astro', baseCss)).size < 32_768,
        `shared ${baseCss} must stay route-scoped (< 32 KiB)`
      );

      for (const relHtml of ['index.html', 'migracion/index.html', 'seguridad/index.html']) {
        const builtHtml = readFileSync(path.join(output, relHtml), 'utf8');
        assert.doesNotMatch(
          builtHtml,
          /fonts\.googleapis\.com|fonts\.gstatic\.com/,
          `${relHtml} must not depend on external Google Fonts`
        );
        assert.ok(
          builtHtml.includes(
            `<link rel="preload" href="${prefix}/_astro/inter-latin-wght-normal.`
          ) && builtHtml.includes('as="font" type="font/woff2" crossorigin'),
          `${relHtml} must preload the self-hosted Inter Latin font under ${base}`
        );
        if (relHtml !== 'index.html') {
          assert.doesNotMatch(
            builtHtml,
            /\/_astro\/Landing\.[^"']+\.css/,
            `${relHtml} must not load the landing-only stylesheet`
          );
        }
      }

      // Shared Base.*.css must precede route-specific stylesheets so equal-specificity
      // page overrides (.ct-contribute-l h2, .rm-vote-l h2, .sb-manifesto-l h2) win.
      const contactoHtml = readFileSync(path.join(output, 'contacto/index.html'), 'utf8');
      const baseCssIndex = contactoHtml.indexOf(`/_astro/${baseCss}`);
      const contactoCssMatch = contactoHtml.match(/\/_astro\/Contacto\.[^"']+\.css/);
      assert.ok(baseCssIndex !== -1 && contactoCssMatch, 'expected Base and Contacto CSS links');
      assert.ok(
        baseCssIndex < contactoHtml.indexOf(contactoCssMatch[0]),
        `Base.*.css must load before Contacto.*.css under ${base}`
      );

      for (const lang of ['es', 'en']) {
        const manual = JSON.parse(
          readFileSync(path.join(website, `src/content/manual/${lang}.json`), 'utf8')
        );

        // Validate every multi-page docs route in both locales.
        for (const docRoute of docsRoutes) {
          const relDir = lang === 'es' ? docRoute.slice(1) : `en${docRoute}`;
          const pageHtml = readFileSync(path.join(output, relDir, 'index.html'), 'utf8');
          assert.ok(pageHtml.includes(`<html lang="${lang}"`), `${lang} ${docRoute} lang attr`);
          assert.equal(
            [...pageHtml.matchAll(/<h1\b/g)].length,
            1,
            `${lang} ${docRoute} must have exactly one <h1>`
          );

          // Validate all same-site links resolve to built pages or assets.
          for (const [, rawHref] of pageHtml.matchAll(
            /href="([^"?#]*)(?:\?[^"#]*)?(#[^"]*)?"/g
          )) {
            if (!rawHref.startsWith('/') || rawHref.startsWith('//')) continue;
            assert.ok(
              rawHref === prefix || rawHref.startsWith(`${prefix}/`),
              `${lang} ${docRoute}: ${rawHref} lacks base ${base}`
            );
            const targetRoute = rawHref.slice(prefix.length).replace(/^\//, '');
            const target = path.join(output, targetRoute);
            assert.ok(
              existsSync(target) || existsSync(path.join(target, 'index.html')),
              `${lang} ${docRoute}: missing ${rawHref}`
            );
          }

          // Validate in-page anchors exist in the same page.
          for (const [, hash] of pageHtml.matchAll(/href="#([^"]+)"/g)) {
            assert.ok(pageHtml.includes(`id="${hash}"`), `${lang} ${docRoute}: missing #${hash}`);
          }
        }

        // Hub page exposes progressive global search and all core guides + verticals.
        const hubHtml = readFileSync(
          path.join(output, lang === 'es' ? 'docs/index.html' : 'en/docs/index.html'),
          'utf8'
        );
        assert.ok(hubHtml.includes('data-docs-global-search hidden'));
        assert.ok(hubHtml.includes(manual.ui.title));
        for (const guide of manual.guides) {
          assert.ok(hubHtml.includes(guide.title), `${lang} hub missing guide ${guide.slug}`);
        }
        for (const vertical of manual.verticals) {
          assert.ok(hubHtml.includes(vertical.title), `${lang} hub missing vertical ${vertical.slug}`);
        }

        // Verify v1.21.0 profitability screenshots are shipped and linked on /docs/rentabilidad.
        const profHtml = readFileSync(
          path.join(
            output,
            lang === 'es' ? 'docs/rentabilidad/index.html' : 'en/docs/rentabilidad/index.html'
          ),
          'utf8'
        );
        for (const file of [
          'rentabilidad-cierre-dia.webp',
          'rentabilidad-reporte.webp',
          'rentabilidad-comisiones.webp',
        ]) {
          assert.ok(profHtml.includes(`/capturas/${file}`), `${lang} profitability missing ${file}`);
          assert.ok(statSync(path.join(output, 'capturas', file)).size > 0);
        }

        const locale = JSON.parse(
          readFileSync(path.join(website, `src/i18n/${lang}.json`), 'utf8')
        );
        const html = readFileSync(
          path.join(output, lang === 'es' ? 'index.html' : 'en/index.html'),
          'utf8'
        );
        const expectedRssHref = `${prefix}/rss.xml`;
        assert.ok(
          html.includes(
            `<link rel="alternate" type="application/rss+xml" title="${locale.footer.rssTitle}" href="${expectedRssHref}">`
          ),
          `${lang} landing must include the RSS alternate link under ${base}`
        );
        assert.match(
          html,
          new RegExp(
            `<footer\\b[\\s\\S]*href="${expectedRssHref.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')}"[^>]*>\\s*RSS\\s*<\\/a>[\\s\\S]*<\\/footer>`
          ),
          `${lang} footer must include a subtle RSS link under ${base}`
        );
        assert.ok(html.includes('data-waitlist-form'), `${lang} landing must render WaitlistForm`);
        const waitlistForm = html.match(/<form\b[^>]*data-waitlist-form[^>]*>/)?.[0] ?? '';
        // Without the script a native submit must not post the email to the endpoint.
        assert.doesNotMatch(waitlistForm, /\saction=/);
        assert.ok(waitlistForm.includes(`data-endpoint="${WAITLIST_ENDPOINT}"`));
        assert.match(html, /<button\b[^>]*class="[^"]*pv-waitlist-submit[^"]*"[^>]*\sdisabled/);
        assert.ok(html.includes(`data-lang="${lang}"`));
        assert.ok(html.includes('name="crossPromo"'));
        assert.ok(html.includes('aria-live="polite"'));
        assert.ok(html.includes(locale.waitlist.submit));
        assert.ok(html.includes(locale.waitlist.crossPromo));
        assert.match(locale.waitlist.consent ?? '', /\S/, `${lang} needs waitlist.consent copy`);
        assert.match(
          html,
          new RegExp(`<p class="pv-waitlist-consent"[^>]*>${locale.waitlist.consent}</p>`),
          `${lang} waitlist must render its consent line`
        );
        assert.doesNotMatch(
          html,
          /<script\b[^>]*challenges\.cloudflare\.com/i,
          `${lang} landing must not eagerly load Turnstile on initial page load`
        );
        const gallery = html.match(/<section\b[^>]*id="capturas"[^>]*>([\s\S]*?)<\/section>/)?.[1];
        assert.ok(gallery, `${lang} must render the gallery in the landing page`);
        assert.ok(gallery.includes(locale.shots.title));
        assert.ok(gallery.includes(locale.shots.note));
        const images = [...gallery.matchAll(/<img\b[^>]*>/g)].map(match => match[0]);
        assert.equal(images.length, shots.length);

        for (const [index, file] of shots.entries()) {
          const src = `${prefix}/capturas/${file}.webp`;
          assert.ok(
            images[index].includes(`src="${src}"`),
            `${lang}: expected ${src}, got ${images[index]}`
          );
          assert.match(images[index], /width="1280" height="800"/);
          assert.ok(images[index].includes(`loading="${index === 0 ? 'eager' : 'lazy'}"`));
          assert.match(images[index], /alt="[^"]+"/);
          // Native links work with keyboard, touch, JS disabled and browser zoom.
          const link = [...gallery.matchAll(/<a\b[^>]*>/g)].find(match =>
            match[0].includes(`href="${src}"`)
          );
          assert.ok(link, `${lang}: ${file} needs a full-resolution link`);
          assert.match(link[0], /aria-label="[^"]+"/);
          assert.ok(statSync(path.join(output, 'capturas', `${file}.webp`)).size > 0);
        }
      }

      const waitlistCss = astroAssets
        .filter(name => name.endsWith('.css'))
        .map(name => readFileSync(path.join(output, '_astro', name), 'utf8'))
        .filter(css => css.includes('.pv-waitlist'))
        .join('\n');
      assert.ok(waitlistCss.length > 0, `expected emitted WaitlistForm CSS under ${base}`);
      assert.doesNotMatch(waitlistCss, /pv-waitlist[^}]*border-(?:left|inline-start)/i);
    } finally {
      rmSync(output, { recursive: true, force: true });
    }
  });
}

test('built waitlist passes PUBLIC_TURNSTILE_SITE_KEY without eager Turnstile script tags', () => {
  const output = mkdtempSync(path.join(os.tmpdir(), 'puntovivo-waitlist-key-'));
  const testSiteKey = '0x4AAAAtestSiteKey';
  try {
    execFileSync(
      process.execPath,
      [path.join(website, 'node_modules/astro/bin/astro.mjs'), 'build', '--outDir', output],
      {
        cwd: website,
        env: {
          ...process.env,
          SITE_BASE_PATH: '/',
          PUBLIC_TURNSTILE_SITE_KEY: testSiteKey,
          ASTRO_TELEMETRY_DISABLED: '1',
        },
        timeout: 120_000,
        stdio: 'pipe',
      }
    );

    for (const relHtml of ['index.html', 'en/index.html']) {
      const html = readFileSync(path.join(output, relHtml), 'utf8');
      assert.ok(
        html.includes(`data-turnstile-site-key="${testSiteKey}"`),
        `${relHtml} must embed the build-time Turnstile site key`
      );
      assert.doesNotMatch(
        html,
        /<script\b[^>]*challenges\.cloudflare\.com/i,
        `${relHtml} must keep Turnstile lazy-loaded even when site key is configured`
      );
    }
  } finally {
    rmSync(output, { recursive: true, force: true });
  }
});
