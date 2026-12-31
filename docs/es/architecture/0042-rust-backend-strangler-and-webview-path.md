# 0042: Strangler del backend en Rust y ruta de escritorio con WebView del sistema

**Idioma:** Español · [English](../../architecture/0042-rust-backend-strangler-and-webview-path.md)

> Estado: aceptada
> Fecha: 27 de diciembre de 2026
> Sustituye a: [ADR-0033](./0033-desktop-stack-stays-on-electron.md)

## Contexto

[ADR-0033](./0033-desktop-stack-stays-on-electron.md) mantuvo a Puntovivo en
Electron con base en una app pequeña de control medida en macOS con Apple
Silicon. Ese registro advirtió que nada se había medido en Windows ni en el
propio Puntovivo.

La mayoría de las cajas cliente de Puntovivo ejecutan hardware Windows modesto
(4 GB de RAM y procesadores clase Celeron). Mediciones posteriores en hardware
objetivo con Windows 11 (4 GB de RAM, 4 vCPU) mostraron que la aplicación
empaquetada en Electron (`puntovivo.exe`) consume 390.4 MB de bytes privados y
601.6 MB de working set en reposo, reduce la RAM disponible del sistema en
451 MB (`1485 -> 1034 MB`) y alcanza 735.2 MB de working set con paginación
intensa durante pruebas prolongadas de cobro.

En contraste, un prototipo equivalente que sirvió el bundle real compilado de
React de Puntovivo (`apps/web/dist`) desde un servidor nativo en Rust con `axum`
dentro de Windows WebView2 (`tao` + `wry`) registró 142.5 MB de bytes privados
(16.4 MB para el proceso del backend en Rust) y 349.3 MB de working set, con una
reducción de RAM disponible del sistema de 144 MB (`1576 -> 1432 MB`): una
disminución del 63.5% en bytes privados y del 68.1% en impacto sobre la RAM
física, porque Windows 11 comparte los binarios de solo lectura de WebView2 entre
procesos del sistema operativo.

El análisis estático de dependencias de `packages/server/src` también mostró que
los casos de uso, servicios, utilidades de base de datos y enrutadores tRPC
forman un solo ciclo grande de importaciones, lo que descarta un reemplazo
módulo por módulo en proceso con Node-API (`napi-rs`) sin desenredar primero
todo el grafo. Mientras tanto, se verificó compatibilidad bidireccional de
SQLCipher entre `better-sqlite3-multiple-ciphers` (`cipher = 'sqlcipher'`,
`legacy = 4`, clave hexadecimal cruda de 64 caracteres) y `rusqlite` en Rust
(`bundled-sqlcipher-vendored-openssl`), incluida la coexistencia concurrente en
WAL, consultas FTS5 `MATCH`, transacciones `BEGIN IMMEDIATE` y rechazo de claves
incorrectas.

## Decisión

Puntovivo adopta una migración en dos etapas hacia un backend nativo en Rust,
conservando la interfaz web existente en HTML/React (`apps/web`) para que el
escritorio, el hub local y los futuros despliegues en la nube compartan una sola
base de código de interfaz:

1. **Etapa 1 — Backend Strangler Fig en Rust (`rust/`):** Incorporar un
   workspace de Cargo en `rust/` con `pv-db` (capa SQLite compatible con
   SQLCipher que preserva la cadena actual de migraciones y las invariantes de
   inquilino y sede) y `pv-trpc` (puerta de entrada HTTP en `axum` que
   implementa `/api/health`, solicitudes tRPC v11 en JSON plano simples y por
   lotes con soporte para `allowMethodOverride`, y un proxy inverso transparente
   hacia el servidor Fastify existente para los procedimientos aún no migrados).
   Los procedimientos se migran dominio por dominio sobre la misma base de datos
   SQLCipher en WAL hasta que Fastify no tenga rutas pendientes.
2. **Etapa 2 — Transición del shell de escritorio tras retirar Fastify:**
   Electron sigue siendo el shell de escritorio publicado mientras migran los
   dominios del backend. Cuando `pv-trpc` cubra toda la superficie HTTP/SSE, los
   workers en segundo plano y las operaciones embebidas del host que hoy expone
   el worker thread del servidor, el shell de escritorio pasará a Tauri v2
   (WebView2 del sistema en Windows, WKWebView en macOS y WebKitGTK en Linux).
   `pv-desktop` guarda sus secretos en el almacén nativo de credenciales
   (Keychain en macOS, Administrador de credenciales en Windows y Secret Service
   en Linux). En macOS y Windows copia los que Electron selló con `safeStorage`
   la primera vez que abre una instalación existente y deja los originales en su
   lugar. Linux aún necesita una versión puente que los reselle; mientras tanto,
   `pv-desktop` no inicia allí sobre una instalación de Electron. Volver a
   Electron solo funciona si se cumplen tres condiciones: Electron creó el
   negocio, una versión 1.11 o posterior dejó su secreto de auditoría en
   `.anchorkey.enc` y la versión de Electron conoce las migraciones ya aplicadas.
   `pv-desktop` no escribe sobres de `safeStorage`, así que Electron informa que
   un negocio creado por `pv-desktop` está dañado y rechaza el historial de
   auditoría de uno que nunca tuvo ese archivo. Los datos siguen intactos y
   `pv-desktop` los sigue abriendo.

## Consecuencias

- **Estabilidad de contrato:** `apps/web` continúa llamando a `/api/trpc`,
  `/api/health`, `/api/realtime/*` y las rutas de artefactos binarios sin romper
  la API. Los lotes HTTP de tRPC mixtos que contienen procedimientos en Rust y
  en Fastify se dividen y reensamblan de forma transparente en `pv-trpc`.
- **Fuente única de verdad para el esquema y las invariantes:** Las migraciones
  de Drizzle en `packages/server/src/db/migrations/` siguen siendo la definición
  canónica del esquema durante la coexistencia. Sin un Fastify detrás, `pv-db`
  aplica esos mismos archivos para crear o actualizar la base, con el archivo
  para él solo, en una única transacción y después de una copia comprobada en
  `pre-migration/`. Rechaza una base que migró una versión más nueva y, fuera de
  desarrollo, una sin historial de migraciones, que solo Fastify puede adoptar.
  Los manejadores en Rust aplican
  el mismo aislamiento multiinquilino (`tenant_id`), confinamiento de sede por
  dispositivo emparejado, verificación de contraseñas Argon2id (64 MiB),
  rotación de familias de tokens de actualización y atomicidad de escritura con
  `BEGIN IMMEDIATE`.
- **Propiedad exclusiva de los workers:** Cada uno de los ocho workers en
  segundo plano se ejecuta en Fastify o en Rust en cada momento, nunca en ambos
  procesos contra la misma base de datos.
- **Límite de licencias:** Todo crate de Rust agregado en `rust/` debe ser
  compatible con la licencia `AGPL-3.0-only` de Puntovivo (priorizando
  dependencias MIT y Apache-2.0), y no se copia código de proyectos externos
  bajo GPL o AGPL.
- **Apertura de motor de almacenamiento:** `pv-db` aísla las consultas SQL
  detrás de módulos de repositorio por dominio para que un futuro despliegue en
  la nube pueda elegir SQLite por inquilino o PostgreSQL sin reescribir la capa
  HTTP ni la lógica de dominio.

## Alternativas descartadas

- **Permanecer indefinidamente en Electron + Node.js:** No permite cumplir el
  objetivo de 4 GB de RAM en cajas Windows de bajas especificaciones sin
  paginación durante turnos sostenidos.
- **Reescribir la interfaz en un toolkit nativo de Rust (GPUI, Iced, Slint):**
  Descarta `apps/web` y divide el escritorio del companion local, la pantalla de
  cliente y las futuras superficies web en la nube.
- **Migración en proceso con `napi-rs` dentro de Fastify:** Bloqueada por el
  ciclo de importaciones del servidor, mantiene el piso de memoria de Node.js y
  V8 hasta el paso final y añade complejidad de empaquetado de Node-API entre
  plataformas.
- **Reescritura completa de una sola vez:** Congela la entrega de producto y
  arriesga regresiones fiscales, de inventario y de sesiones de caja sin
  verificación incremental en producción.

## Verificación

- **Interoperabilidad bidireccional de SQLCipher:** Se verificó lectura,
  escritura, FTS5 `MATCH`, `BEGIN IMMEDIATE`, `PRAGMA integrity_check`, rechazo
  de clave incorrecta y acceso concurrente en WAL entre
  `better-sqlite3-multiple-ciphers` y `rusqlite`
  (`bundled-sqlcipher-vendored-openssl`).
- **Benchmark de memoria en Windows 11:** Medido en una VM Windows 11 24H2 con
  4 GB de RAM y 4 vCPU comparando `puntovivo.exe` empaquetado (390.4 MB de bytes
  privados, -451 MB de RAM disponible) frente al prototipo Rust `axum` +
  WebView2 sirviendo `apps/web/dist` (142.5 MB de bytes privados, -144 MB de RAM
  disponible).
- **Verificación incremental en ejecución:** Cada ola migrada debe aprobar
  `cargo test`, `cargo clippy`, `cargo fmt --check` y una verificación de
  integración HTTP en vivo redirigiendo las rutas aún no migradas hacia Fastify
  sobre una base de datos SQLite compartida.
