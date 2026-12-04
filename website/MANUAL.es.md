# Mantenimiento del manual de usuario

**Idioma:** Español · [English](MANUAL.md)

La documentación de usuario vive como un centro multi-página bajo `/docs` y `/en/docs`:

- `/docs` — portada con buscador global local, ruta rápida de 4 pasos, tarjetas de guías, verticales y FAQ destacadas.
- `/docs/empezar`, `/docs/operacion`, `/docs/rentabilidad`, `/docs/administracion` — guías temáticas paso a paso con capturas WebP y vista ampliada nativa (`<dialog>`).
- `/docs/verticales` y `/docs/verticales/[slug]` — comparativa y guías especializadas para los 7 tipos de negocio (`tienda`, `ferreteria`, `restaurante`, `comida-rapida`, `mayorista`, `carniceria`, `drogueria`).
- `/docs/faq` — preguntas frecuentes filtrables por tema usando acordeones nativos `<details>`.

Los textos están en `src/content/manual/es.json` y `en.json`, separados del copy de marketing. Conserve la paridad estructural, el trato neutro de **usted** en español y los mismos slugs e identificadores en ambos idiomas. Todo se renderiza de forma estática; la búsqueda global y los filtros funcionan sin servidor y degradan sin JavaScript.

Para agregar una nueva vertical en el futuro, añada su entrada en `verticals` en `es.json` y `en.json` y registre su ruta en `src/lib/routeMeta.js`; las rutas dinámicas `[slug].astro` generan ambas versiones automáticamente.

Antes de actualizar instrucciones, inspeccione la pantalla correspondiente de la aplicación, las restricciones por rol y módulo y el comportamiento del servidor. La versión documentada (`DOCS_RELEASE_TAG`) vive en `src/lib/docsData.js`.

Ejecute `pnpm test` y `SITE_BASE_PATH=/ pnpm build` desde `website/`. Las pruebas validan paridad ES/EN, registro en español, metadatos SEO, enlaces internos y anclas en todas las páginas bajo `/`, `/puntovivo` y `/puntovivo/`.
