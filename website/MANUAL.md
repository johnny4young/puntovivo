# User manual maintenance

**Language:** English · [Español](MANUAL.es.md)

User documentation runs as a static multi-page hub under `/docs` and `/en/docs`:

- `/docs` — hub home with client-side global search, 4-step quick start, topic cards, vertical links, and featured FAQs.
- `/docs/empezar`, `/docs/operacion`, `/docs/rentabilidad`, `/docs/administracion` — step-by-step guides with WebP screenshots and a native `<dialog>` lightbox.
- `/docs/verticales` and `/docs/verticales/[slug]` — comparison table and dedicated playbooks for all 7 business verticals (`tienda`, `ferreteria`, `restaurante`, `comida-rapida`, `mayorista`, `carniceria`, `drogueria`).
- `/docs/faq` — filterable FAQ groups built with native `<details>` accordions.

All user-facing copy lives in `src/content/manual/es.json` and `en.json`, separate from marketing copy. Keep exact structural parity, neutral Latin American **usted** register in Spanish, and stable slugs and anchor IDs across both locales. Everything renders statically; search and filters run locally with progressive enhancement.

To add a new vertical later, add its entry to `verticals` in both `es.json` and `en.json` and register its route in `src/lib/routeMeta.js`; the dynamic `[slug].astro` pages emit both locales automatically.

Before updating instructions, inspect the real application screen, role/module gates, and server behavior. The documented release tag (`DOCS_RELEASE_TAG`) lives in `src/lib/docsData.js`.

Run `pnpm test` and `SITE_BASE_PATH=/ pnpm build` from `website/`. Tests validate ES/EN parity, Spanish register, SEO metadata, internal links, and anchors across every docs page under `/`, `/puntovivo`, and `/puntovivo/`.
