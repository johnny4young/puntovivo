# Notas de release centradas en las personas

**Idioma:** Español · [English](../../releases/README.md)

Los releases GitHub comunican producto; no son una copia del log de commits.
Conserva `CHANGELOG.md` como historia técnica generada y agrega aquí un archivo
curado por cada etiqueta pública. El español es el idioma principal: escribe
primero `docs/es/releases/vX.Y.Z.md` y luego su espejo en inglés,
`docs/releases/vX.Y.Z.md`.

## Estructura requerida

Cada nota en español incluye estos títulos, y su espejo en inglés los mismos en
inglés (`## Why this release matters`, `## What changed`, `## Before you use it`,
`## Downloads`):

1. `## Por qué importa este release`: problema que resuelve en lenguaje cotidiano.
2. `## Qué cambió`: agrupado por resultado para el operador, no por área de código.
3. `## Antes de usarlo`: límites, migraciones y evidencia que todavía falta.
4. `## Descargas`: enlace al release GitHub correspondiente y disponibilidad clara por plataforma.

Escribe primero para propietarios, gerentes y cajeros. Los detalles técnicos
van en un apéndice corto o enlace al changelog generado. Nunca insinúes
certificación fiscal, homologación de hardware, nube, cobertura de soporte ni
fecha de entrega sin evidencia reciente.

## Flujo de release

Antes de fusionar una PR de Release Please:

1. Determina la versión propuesta.
2. Agrega a `main` `docs/es/releases/vX.Y.Z.md` y su espejo
   `docs/releases/vX.Y.Z.md`, con la estructura anterior.
3. Contrasta afirmaciones con `docs/PROJECT-STATUS.md` y evidencia del candidato.
4. Ejecuta `pnpm run ci:release` y `pnpm run test:e2e:web:prerelease` (este
   último también corre en el trabajo `web` de `.github/workflows/ci.yml` para
   atrapar selectores rotos antes de etiquetar).
5. Si el ciclo cambió la configuración inicial de instalación, los códigos de
   recuperación, el acceso, el menú de usuario, la cabecera o copias en español
   del marco, valida el **smoke empaquetado real** antes de etiquetar: en local
   con `pnpm --filter @puntovivo/desktop run package:desktop` seguido de
   `node scripts/run-desktop-smoke.mjs --against-packaged apps/desktop/out-builder --renderer`,
   o ejecutando `.github/workflows/build-desktop.yml` con `validate_only=false`
   (`validate_only=true` omite el empaquetado y nunca ejecuta
   `scripts/lib/packaged-first-use-journey.mjs`).
6. Espera que pase el estado `Curated release notes` de la PR.

Evita editar `CHANGELOG.md` a mano en una PR `docs(release)` mientras siga
abierta una PR de Release Please: los commits `docs(...)` están ocultos en el
changelog y no regeneran la rama de release, lo que deja un conflicto que debe
resolverse antes de fusionar.

`ci:release` falla si falta alguna de las dos notas curadas para la versión de
`.release-please-manifest.json`. Este control existe porque v1.11.0 a v1.14.1
y v1.14.3 se publicaron sin ella: el publicador usa la etiqueta, por lo que
una nota posterior solo llega al release mediante edición manual.

El control no se ejecuta solo en una PR de Release Please. Sus commits son de
`github-actions[bot]`, por lo que GitHub mantiene CI como `action_required`
hasta que un mantenedor lo apruebe en Actions. `Curated release notes` no
requiere aprobación: tras cada push a `main`, `.github/workflows/release-please.yml`
lo publica en la PR abierta. Falla si `main` no tiene las dos notas válidas para la
versión propuesta y pasa cuando la tiene. La nota pertenece a `main`, no a la
rama de PR que Release Please reescribe al actualizarla. Como vive en `main`,
no aparece en el diff; confírmala mediante el estado. `main` no exige checks,
por lo que ni el estado ni CI impiden por sí solos fusionar la PR.

Cuando Release Please crea la etiqueta, `.github/workflows/release-please.yml`
usa esa etiqueta exacta y reemplaza el cuerpo generado del release GitHub
con la nota en español, seguida de la nota en inglés en un bloque plegable.
`CHANGELOG.md` sigue disponible para el detalle por commit.

Los merge commits repiten el título de cada PR, así que Release Please lista
dos veces cada PR fusionada. Cada vez que actualiza su PR, el workflow sube a
esa rama un commit que quita las repeticiones de `CHANGELOG.md`.
