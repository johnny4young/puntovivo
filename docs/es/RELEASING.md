# Publicar un release de Puntovivo

**Idioma:** Español · [English](../RELEASING.md)

Cómo llega una versión al release de GitHub, al feed de actualizaciones de
escritorio y al sitio web, qué pasos corren solos y dónde el autor tiene que
dar el visto bueno. Las reglas de contenido de las notas están en
[Notas de release centradas en las personas](./releases/README.md); la
evidencia de candidatos está en
[Pruebas y validación de release](./TESTING.md#requisitos-adicionales-del-candidato-a-versión);
la recuperación en campo tras una actualización mala está en
[Procedimientos operativos](./OPERATIONS-RUNBOOKS.md#update-rollback).

## Qué corre solo

| Etapa                                                                                       | Quién                           | Workflow                                                       |
| ------------------------------------------------------------------------------------------- | ------------------------------- | -------------------------------------------------------------- |
| PR de release: sube la versión en los cuatro `package.json` y en `CHANGELOG.md`             | automático, en cada push        | `.github/workflows/release-please.yml`                         |
| Estado `Curated release notes` en la PR de release                                          | automático, en cada push        | `.github/workflows/release-please.yml`                         |
| Fusionar la PR de release                                                                   | **autor**                       | —                                                              |
| Etiqueta y release de GitHub publicado (no borrador)                                        | automático al fusionar          | `.github/workflows/release-please.yml`                         |
| Cuerpo del release reemplazado por las notas curadas en español e inglés                    | automático al fusionar          | `scripts/publish-human-release-notes.mjs`                      |
| E2E de flujos de dinero sobre la etiqueta, archivo web, instaladores firmados, feed al 10 % | automático al fusionar          | `.github/workflows/release.yml` (llamado como `workflow_call`) |
| Promover el feed al 50 o al 100 %                                                           | **autor**                       | `.github/workflows/update-rollout.yml`                         |
| Sitio de marketing                                                                          | automático con cambios al sitio | `.github/workflows/deploy-web.yml`                             |

Fusionar la PR de release es el paso público: la etiqueta y el release de GitHub
existen segundos después, los instaladores se adjuntan mientras el run continúa
y el feed de actualizaciones llega al 10 % de las cajas cuando el run termina.
Todos los paquetes son `"private": true`; nada se publica en un registro de
paquetes.

## Release de rutina, paso a paso

### 1. Acordar la versión

release-please propone la siguiente versión a partir de los Conventional Commits
desde la última etiqueta y mantiene una sola PR de release abierta desde la rama
`release-please--branches--main--components--puntovivo`. Lee la propuesta:

```sh
gh pr list --head release-please--branches--main--components--puntovivo --json number,title,url
```

Confirma la versión con el autor. Forzar otra versión no se ha hecho en la
historia de este repositorio; pregúntale al autor antes de intentarlo.

### 2. Preparar el release en main

Con una PR normal hacia `main`, antes de fusionar la PR de release:

1. Escribe primero `docs/es/releases/vX.Y.Z.md` y luego su espejo en inglés
   `docs/releases/vX.Y.Z.md`, según
   [Notas de release centradas en las personas](./releases/README.md). La
   primera línea debe ser `# Puntovivo vX.Y.Z — <title>`, ambos archivos llevan
   sus cuatro títulos obligatorios y cada uno necesita al menos 120 palabras.
2. Contrasta cada afirmación con `docs/PROJECT-STATUS.md` y actualiza ese
   archivo cuando el release lo cambie.
3. Usa un commit `docs(release): ...`. Ese tipo está oculto en
   `release-please-config.json`, así que no aparece en el changelog.
4. No edites `CHANGELOG.md` a mano mientras haya una PR de release abierta.

Las notas van en `main`, no en la rama de la PR de release, que release-please
reescribe; el trabajo de publicación hace checkout de la etiqueta, así que una
nota agregada después de fusionar nunca llega al release.

### 3. Correr las validaciones sobre el commit del release

- Espera a que el estado `Curated release notes` de la PR de release sea
  `success`. Se publica después de cada push a `main`.
- El CI propio de la PR de release queda retenido como `action_required` porque
  sus commits vienen de `github-actions[bot]`. Apruébalo en Actions y espera a
  que pase. `main` no exige checks de estado, así que nada te bloquea la fusión.
- En local, desde la cabeza de la PR de release: `pnpm run ci:release` y
  `pnpm run test:e2e:web:prerelease`.
- Si el ciclo cambió la configuración inicial, los códigos de recuperación, el
  acceso, el menú de usuario, la cabecera, textos en español del marco o el
  empaquetado de escritorio, valida el smoke empaquetado real antes de fusionar:
  en local con `pnpm --filter @puntovivo/desktop run package:desktop` seguido de
  `node scripts/run-desktop-smoke.mjs --against-packaged apps/desktop/out-builder --renderer`,
  o ejecutando `.github/workflows/build-desktop.yml` con `validate_only=false`
  para el commit exacto (ver el paso 5). No dependas de `validate_only=true`:
  ese modo omite el empaquetado y nunca ejecuta
  `scripts/lib/packaged-first-use-journey.mjs`.
- Cuáles [verificaciones de candidato](./TESTING.md#requisitos-adicionales-del-candidato-a-versión)
  debe completar un release de rutina: pregúntale al autor.

### 4. Revisar los prerrequisitos

Solo nombres; nunca imprimas ni copies los valores.

- Secretos del repositorio para firmar y notarizar en macOS:
  `APPLE_CERT_P12_BASE64`, `APPLE_CERT_PASSWORD`, `APPLE_ID`,
  `APPLE_ID_PASSWORD`, `APPLE_TEAM_ID`. Sin el par del certificado el build de
  macOS se firma ad hoc, pasa el smoke y **no se sube**: el release sale sin
  instalador de macOS y sin `latest-mac.yml`.
- Secretos del repositorio para el sitio: `CLOUDFLARE_API_TOKEN`,
  `CLOUDFLARE_ACCOUNT_ID`.
- Variable del repositorio `PRODUCTION_API_URL`, que llega al build del archivo
  web como `VITE_API_URL`. Si debe estar definida: pregúntale al autor.
- El entorno `github-pages` sirve el feed de actualizaciones.
- Todo lo demás usa el `GITHUB_TOKEN` del run; no hace falta un token personal.
- En local: `gh` con sesión y permiso de escritura, Node de `.nvmrc` y la
  versión de pnpm del campo `packageManager` de la raíz.

`gh secret list` y `gh variable list` muestran qué nombres existen.

### 5. Opcional: construir el candidato antes de fusionar

`.github/workflows/build-desktop.yml` empaqueta y prueba un commit exacto sin
publicar nada. Sus entradas:

| Entrada         | Significado                                                   |
| --------------- | ------------------------------------------------------------- |
| `candidate_sha` | SHA completo de 40 caracteres                                 |
| `linux`         | build en `ubuntu-latest` (activo por defecto)                 |
| `mac`           | macOS 15 y 26 arm64; se cobra a diez veces la tarifa de Linux |
| `win`           | build en `windows-latest`                                     |
| `soak`          | soak de escritorio de 20 minutos en Windows                   |
| `validate_only` | omite el empaquetado; más rápido, sin artefactos              |
| `harness`       | autoprueba del arnés de hardware objetivo (necesita `win`)    |

```sh
gh workflow run build-desktop.yml --ref main -f candidate_sha=<sha> -f win=true
```

Los runners de macOS se comparten con otros repositorios; elige solo las
plataformas que el cambio necesita.

### 6. Detenerse hasta tener el OK explícito del autor

No fusiones la PR de release sin él. Muéstrale al autor:

- la versión y el enlace a la PR de release;
- los dos archivos de notas en `main` y el estado `Curated release notes`;
- los resultados de CI, `ci:release` y el E2E de prerelease, más cualquier
  build de candidato;
- si los secretos de firma de macOS están presentes.

### 7. Publicar

El autor fusiona la PR de release. Las PR de release anteriores se fusionaron
con un merge commit. Ese push a `main` inicia el run de
`.github/workflows/release-please.yml` que crea la etiqueta y el release de
GitHub, y luego:

1. `curate-release-notes` reemplaza el cuerpo generado con la nota en español
   seguida de la inglesa en un bloque plegado.
2. `build-artifacts` llama a `.github/workflows/release.yml` con la etiqueta:
   - `e2e-web` corre los flujos de dinero de prerelease sobre `refs/tags/vX.Y.Z`;
   - `release-web` construye `apps/web` y sube `puntovivo-web-vX.Y.Z.zip`;
   - `release-desktop` empaqueta Linux, macOS y Windows, prueba cada paquete y
     sube el instalador y su blockmap;
   - `publish-feed` reescribe los feeds `latest*.yml` hacia las descargas del
     release, escribe `update-policy.json` al 10 %, los adjunta al release y los
     despliega en GitHub Pages.

### 8. Vigilar el run

```sh
gh run list --workflow release-please.yml --limit 1
gh run watch <run-id>
```

`publish-feed` necesita todas las ramas de `release-desktop`, así que una sola
plataforma fallida deja el feed sin publicar. Los instaladores ya subidos se
quedan en el release.

- **Falla solo del workflow** (el YAML o una herramienta del runner, no el
  código etiquetado): corrígela con una PR hacia `main` y reconstruye la
  etiqueta existente. Un dispatch usa el workflow de `main` y hace checkout del
  código de la etiqueta. Así se recuperó v1.21.0 de una falla de empaquetado en
  Windows.

  ```sh
  gh workflow run release.yml --ref main -f tag=vX.Y.Z -f rollout_percentage=10
  ```

  Las entradas son `tag` y `rollout_percentage` (`10`, `50` o `100`). Las
  subidas usan `--clobber`, así que una reconstrucción reemplaza los assets con
  el mismo nombre. Un dispatch es una acción pública: pide antes el OK del
  autor.

- **Falla en el código etiquetado**: la etiqueta no puede cambiar. Lleva un
  `fix:` a `main` y publica el siguiente parche.
- **Falló el trabajo de notas curadas**: desde un checkout de la etiqueta, con
  el OK del autor, ejecuta `node scripts/publish-human-release-notes.mjs vX.Y.Z`.

### 9. Verificar el release publicado

```sh
gh release view vX.Y.Z --json isDraft,isPrerelease,assets --jq '{isDraft,isPrerelease,assets:[.assets[].name]}'
curl -fsS https://johnny4young.github.io/puntovivo/update-policy.json
curl -fsS https://johnny4young.github.io/puntovivo/latest.yml | head -3
```

- El release no es borrador ni prerelease y lleva diez assets:
  `puntovivo-web-vX.Y.Z.zip`, `Puntovivo-X.Y.Z-linux-x86_64.AppImage`,
  `Puntovivo-X.Y.Z-mac-arm64.zip` y `Puntovivo-X.Y.Z-win-x64.exe` (los dos
  últimos con su `.blockmap`), `latest.yml`, `latest-mac.yml`,
  `latest-linux.yml` y `update-policy.json`.
- El cuerpo empieza con `# Puntovivo vX.Y.Z — `.
- `update-policy.json` en Pages muestra el nuevo `targetVersion` y
  `rolloutPercentage` en 10; cada `latest*.yml` muestra el nuevo `version` y
  `stagingPercentage`.
- https://puntovivo.app muestra la nueva versión. El sitio lee el último
  release en el navegador, así que no hace falta redesplegar. El disparador
  `release` de `.github/workflows/deploy-web.yml` no se activa con releases
  creados por `github-actions[bot]`, que es el caso de todo release de
  release-please.
- `main` lleva la nueva versión en `.release-please-manifest.json` y
  `CHANGELOG.md`.

### 10. Promover el rollout

Cada paso necesita el OK del autor; cuándo avanzar lo decide el autor.

```sh
gh workflow run update-rollout.yml --ref main -f target_tag=vX.Y.Z -f rollout_percentage=50
gh workflow run update-rollout.yml --ref main -f target_tag=vX.Y.Z -f rollout_percentage=100
```

Las entradas son `target_tag` y `rollout_percentage` (`10`, `50` o `100`). El
workflow vuelve a publicar el feed archivado en el release; nunca reconstruye un
instalador. Verifica de nuevo `update-policy.json` después.

### 11. Después

- En Windows y Linux una actualización espera a que un administrador pulse
  **Reiniciar para instalar**; ver
  [Procedimientos operativos](./OPERATIONS-RUNBOOKS.md#update-rollback).
- `.github/workflows/build-desktop.yml` define `PREVIOUS_RELEASE` y
  `PREVIOUS_ELECTRON` como línea base para
  `scripts/verify-safe-storage-upgrade.mjs`, que falla a propósito si ni
  Electron ni `apps/desktop/src/main/db-key-store.ts` cambian respecto a ella.
  No los subas tras un release de rutina; actualízalos solo en la PR que suba
  Electron o modifique `apps/desktop/src/main/db-key-store.ts`.
- Borra el worktree y la rama de la PR de notas. release-please es dueño de la
  rama de la PR de release.

## Revertir

- **No hay downgrade remoto.** Una caja nunca instala una versión menor y
  `.github/workflows/update-rollout.yml` no tiene modo de reversión. Recuperar
  una caja es el procedimiento con instalador manual de
  [Procedimientos operativos](./OPERATIONS-RUNBOOKS.md#update-rollback).
- **Corregir hacia adelante** es el camino normal: lleva el `fix:` a `main` y
  publica el siguiente parche.
- **Frenar la propagación:** `.github/workflows/update-rollout.yml` acepta
  cualquier etiqueta con un feed archivado, así que publicar el feed de la
  etiqueta anterior frenaría a las cajas que todavía no se actualizaron. Nunca
  se ha usado así; pregúntale primero al autor.
- **Borrar una etiqueta o un release de GitHub** nunca se ha hecho, y
  release-please lee ambos; pregúntale al autor.
- **Sitio web**: sus despliegues son independientes de los releases. Para
  revertir uno: pregúntale al autor.
