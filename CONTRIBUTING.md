# Contribuir a Puntovivo

**Idioma:** Español · [English](./CONTRIBUTING.en.md)

Gracias por su interés en Puntovivo. Esta guía reúne lo esencial para trabajar
en el código del proyecto.

## Preparar el entorno de desarrollo

Requisitos: Node.js `>=26.15.1`, pnpm `11.29.1` (mediante Corepack; Node 25+ ya no lo incluye:
`npm install --global corepack`).

```bash
corepack enable
pnpm install --frozen-lockfile
pnpm --filter @puntovivo/desktop run native:ensure:electron   # verify the bundled Node-API prebuild loads under Electron
```

`better-sqlite3-multiple-ciphers` y `argon2` distribuyen binarios Node-API precompilados,
por lo que nada se recompila desde el código fuente; el último comando solo
comprueba que el binario incluido cargue en Electron. Si falla, consulte
[Solución de problemas](./docs/es/TROUBLESHOOTING.md#1-un-módulo-nativo-no-carga). El
[README](./README.md) lista los comandos de desarrollo.

## Dónde empezar

Si es su primera contribución, revise los issues abiertos con las etiquetas
[`good first issue`](https://github.com/johnny4young/puntovivo/issues?q=is%3Aissue+is%3Aopen+label%3A%22good+first+issue%22)
o [`help wanted`](https://github.com/johnny4young/puntovivo/issues?q=is%3Aissue+is%3Aopen+label%3A%22help+wanted%22).
El monorepo se organiza en cuatro áreas principales:

| Paquete | Responsabilidad |
| --- | --- |
| `packages/shared` | Contratos puros de dominio (dinero, unidades, fechas ISO, reglas fiscales y roles) |
| `apps/web` | Interfaz React 19, traducciones `es`/`en` y flujos de caja, inventario y reportes |
| `packages/server` | API Fastify + tRPC, migraciones Drizzle y persistencia SQLite |
| `apps/desktop` | Empaquetado Electron, preload IPC seguro y ciclo de actualizaciones |

## Convenciones de commits

Este repositorio usa [Conventional Commits](https://www.conventionalcommits.org/):
`feat:`, `fix:`, `refactor:`, `docs:`, `build:`, `chore:`, `ci:`, `test:`,
`perf:`. Indique el módulo como alcance, por ejemplo, `feat(products):`, `fix(auth):`.

release-please automatiza las versiones y el registro de cambios a partir de
estos tipos de commit; por eso deben describir el cambio con precisión.

## Verificaciones antes de abrir un PR

Ejecute la validación de CI del área modificada; son los mismos comandos que usa CI:

| Área                                                    | Comando                      |
| ------------------------------------------------------- | ---------------------------- |
| `packages/shared` (contratos compartidos)               | `pnpm run ci:shared`         |
| `apps/web` (React / TypeScript)                         | `pnpm run ci:web`            |
| `packages/server` (backend)                             | `pnpm run ci:server`         |
| `apps/desktop/src/main` (proceso principal de Electron) | `pnpm run ci:desktop`        |
| Documentación (`README*`, `CONTRIBUTING*`, `docs/`)     | `pnpm run ci:docs`           |
| `e2e/web` o los flujos de ingreso, ventas o inventario  | `pnpm run test:e2e:web`      |
| `e2e/electron` o el arranque de Electron                | `pnpm run test:e2e:electron` |

Cada comando ejecuta comprobación de tipos, lint y pruebas; web y desktop también
compilan. Si un cambio afecta al frontend y al backend, deben pasar tanto
`ci:web` como `ci:server`. Las dos suites de extremo a extremo se ejecutan solo
en local. Todo cambio visible en la interfaz requiere además una comprobación
en vivo de web o Electron.

## Pull requests

- Mantenga un cambio lógico por PR.
- Compruebe que la validación de CI correspondiente pase localmente.
- Internacionalice todos los textos visibles para el usuario en inglés y español;
  el español sigue el [registro del texto del producto](#registro-del-texto-del-producto).
- Un bot revisa primero cada PR e issue externo y deja un comentario con lo
  que falta; consulte el [triage de contribuciones](./docs/es/repository/TRIAGE-REVIEW.md).
- Las guías públicas nuevas necesitan versiones en inglés y español enlazadas
  entre sí. Registre los pares en `docs/translations.json` y ejecute
  `node scripts/check-documentation-translations.mjs`; consulte las
  [reglas de idiomas de la documentación](./docs/TRANSLATIONS.md).

## Registro del texto del producto

Todo texto en español visible para el usuario dentro de la aplicación
(interfaz, errores, recibos, documentos impresos y exportados) usa español
latinoamericano neutro y trata al usuario de usted. Nunca use voseo ni formas
de tú en textos nuevos.

- Imperativos, verbos y posesivos: Seleccione una sede. Ingrese el código.
  Su sesión expiró. ¿Qué desea hacer?
- Las etiquetas que son sustantivos o infinitivos no cambian: Guardar, Cobrar,
  Compra.

## Licencia de contribuciones

Puntovivo tiene doble licencia bajo [GNU AGPLv3](./LICENSE) y una [licencia comercial](./COMMERCIAL-LICENSE.es.md). Al enviar una contribución, usted otorga al titular de los derechos de autor una licencia perpetua, irrevocable, mundial, no exclusiva, libre de regalías y sublicenciable sobre derechos de autor y patentes para usar, modificar, redistribuir y relicenciar su contribución como parte de Puntovivo (incluidas las distribuciones bajo AGPLv3 y licencias comerciales).

## Informar problemas de seguridad

No abra issues públicos para reportar vulnerabilidades. Consulte
[SECURITY (español)](./docs/es/SECURITY.md) para conocer el procedimiento responsable.
