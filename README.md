<div align="center">

<img src="./docs/assets/logo.svg" alt="Puntovivo" width="88" height="88" />

# Puntovivo

**Idioma:** Español · [English](./README.en.md)

### Punto de venta local con funciones fiscales para el comercio latinoamericano

Cobro rápido, control de caja, inventario por sede y preparación fiscal sobre
una base SQLite local, con operación sin conexión antes de depender de la nube.

[![License: AGPL-3.0](https://img.shields.io/badge/License-AGPL--3.0-16a34a.svg)](./LICENSE)
[![CI](https://github.com/johnny4young/puntovivo/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/johnny4young/puntovivo/actions/workflows/ci.yml)
[![Node](https://img.shields.io/badge/node-%3E%3D26.15.1-339933.svg?logo=node.js&logoColor=white)](./package.json)
[![Electron](https://img.shields.io/badge/Electron-45-47848F.svg?logo=electron&logoColor=white)](./apps/desktop)
[![React](https://img.shields.io/badge/React-19-61DAFB.svg?logo=react&logoColor=black)](./apps/web)
[![tRPC](https://img.shields.io/badge/tRPC-11-2596BE.svg?logo=trpc&logoColor=white)](./packages/server)

<br />

<img src="./docs/assets/demo-pos.gif" alt="Recorrido real de Puntovivo: escanear productos, cobrar en efectivo con vueltas sugeridas, opciones de recibo y WhatsApp, y resumen de ventas del día" width="880" />

<br />

**[Piloto en 7 días](./docs/es/PILOT-7-DAYS.md)** · **[Hardware POS comunitario](./docs/es/HARDWARE-POS.md#matriz-comunitaria-de-hardware)** · **[Manual y capturas](https://johnny4young.github.io/puntovivo/#capturas)** · **[Discusiones (Q&A)](https://github.com/johnny4young/puntovivo/discussions)**

</div>

---

## Qué es Puntovivo

Puntovivo es un sistema de punto de venta para comercios latinoamericanos. Su
primer segmento comercial es **el comercio minorista colombiano con 1–10 sedes**:
cobro rápido, control de caja, inventario por sede, auditoría y preparación
fiscal. La base local es la fuente de verdad para que la tienda pueda seguir
vendiendo cuando no tenga conexión.

La misma aplicación React se ejecuta en dos destinos: **escritorio con Electron**
y **navegador**, sobre una API **Fastify + tRPC** integrada. En escritorio, el
servidor corre en un hilo aislado (`worker_threads`) dentro de la aplicación
Electron —sin bloquear el hilo principal de ventanas e IPC— y los datos se
guardan en una base **SQLite** local cifrada con SQLCipher.

Su alcance no es el de un ERP genérico ni una suite que dependa exclusivamente
de la nube. Restaurante, KDS, IA, entregas, API pública y SaaS alojado existen
como módulos o líneas de trabajo; la condición para producción es que el punto
de venta minorista pueda comercializarse de forma responsable.

## Funciones destacadas

- 🧾 **Funciones fiscales desde la base**: perfiles fiscales por negocio,
  catálogos de identificación DIAN, validación del dígito de verificación del
  NIT, plantillas de recibos y una bandeja fiscal persistente. El documento, el
  avance de su numeración y su incorporación a la bandeja se confirman en una
  sola transacción de escritura. Incluye un motor DIAN directo en borrador
  (UBL 2.1, `XAdES-EPES`, SOAP 1.2 y Contingencia tipo 08), aún sin
  certificación de producción.
- 📲 **Envío de recibos bajo control del operador**: una venta completada puede
  generar un recibo de texto para el cliente, preparar un PNG localmente y abrir
  WhatsApp para que el operador lo revise, adjunte y envíe. Puntovivo no carga ni
  envía el recibo en segundo plano.
- 🛒 **Cobro rápido, promociones y teléfono**: escaneo o ingreso de SKU,
  carrito por teclado (`Alt+P` para buscar, `Alt+C` para cantidad y `Alt+D`
  para descuento), barra de comandos, paleta (`Ctrl/⌘+K`), ventas suspendidas,
  hoja de novedades (`F9`) y devolución por recibo sobre la caja. Incluye cobro
  por transferencia con QR por sede, crédito y abonos en caja, promociones
  (`NxM`, monto fijo y porcentaje), combos/kits multi-SKU, etiquetas de góndola
  PDF/ZPL/TSPL, POS táctil (`/touch`) y venta móvil con escáner por cámara.
- 💵 **Control de caja, relevos y cierre del día**: una sesión abierta por caja,
  relevo de turno con conteo ciego por denominaciones, libro de movimientos con
  invariante de saldo esperado, redondeo configurable COP (`$ 50`) y cierre
  guiado desde `Hoy` con firma en pantalla o PIN y resumen para WhatsApp.
- 📦 **Inventario por sede y compras**: autoridad de existencias por sede,
  agregado materializado mantenido por triggers de SQLite, lotes FEFO y radar
  de vencimientos. Incluye matrices de variantes, logística por número de serie,
  transferencias exactas entre sedes, órdenes de compra imprimibles, registro
  de documento de recepción con imagen adjunta y consolidación de compras en
  cuentas por pagar de proveedores.
- 🏪 **Perfiles por vertical y acompañamiento del dueño**: perfiles operativos
  sobre el núcleo minorista para restaurante (rondas, comandas térmicas por
  estación, precuenta y división de cuenta), droguería (fraccionamiento de
  lotes, comparador por dosis, bitácora Resolución 1403, importación INVIMA/CUM
  y libro FNE) y ferretería (unidades/cortes y entrega en obra), además de la
  vista móvil del dueño en Companion con resumen matutino y avisos push.
- 👥 **Personal y prevención de pérdidas**: cambio de empleado en terminal
  compartida, horarios, evidencia de asistencia, correcciones, clasificación de
  horas extra, autorizaciones del gerente con contexto de margen y alertas
  auditables por sede.
- 💾 **Recuperación operativa**: almacenamiento y paquetes de respaldo cifrados,
  instantáneas programadas, ensayos de restauración, carga a una bóveda compatible
  con S3, disposición de datos privados, controles de retención e importación
  guiada para iniciar operaciones.
- 📥 **Importaciones según el origen**: hasta 2.000 productos por archivo con
  tres niveles de precio y CSV codificados en Windows, con perfiles versionados
  para exportaciones probadas de Loyverse, Alegra, Siigo, World Office y Mónica.
  Los formatos desconocidos o modificados usan el mapeo genérico; cada
  importación requiere vista previa y confirmación. La aceptación con cuentas
  reales de terceros sigue pendiente de validación externa.
- 🔒 **Aislamiento entre negocios**: cada consulta se limita al negocio; los
  controles de roles y sede son componentes compartidos, y las pruebas verifican
  el aislamiento entre negocios.
- 🔑 **Recuperación de contraseña sin correo**: una contraseña olvidada se
  recupera desde la pantalla de ingreso con otro administrador, uno de cinco
  códigos de recuperación de un solo uso o, en escritorio, desde el equipo que
  guarda los datos: directamente para el único propietario, o tras la
  autenticación del sistema operativo donde el negocio la activó. Un operador
  también puede emitir un código de emergencia de 15 minutos desde la línea de
  comandos local.
- 🌎 **Interfaz bilingüe y operación sin conexión**: español latinoamericano
  neutro e inglés, autoridad SQLite local y un núcleo persistente de bandejas
  y sincronización para replicación futura en la nube.

## Capturas de pantalla

<div align="center">

|                                                                        Punto de venta                                                                        |                                                                      Inventario                                                                       |
| :----------------------------------------------------------------------------------------------------------------------------------------------------------: | :---------------------------------------------------------------------------------------------------------------------------------------------------: |
| <img src="./docs/assets/screenshots/02-pos.png" alt="Punto de venta con códigos de barras, carrito activo y resumen de pago con IVA incluido" width="420" /> | <img src="./docs/assets/screenshots/03-inventory.png" alt="Inventario con unidades, valor, movimientos y pestaña de vencimientos FEFO" width="420" /> |
|                                                           **Configuración guiada y perfil fiscal**                                                           |                                                                       **Cierre guiado del día**                                                                       |
| <img src="./docs/assets/screenshots/04-company.png" alt="Configuración de la empresa con indicador de preparación para abrir y perfil fiscal" width="420" /> | <img src="./website/public/capturas/cierre-dia.webp" alt="Cierre guiado del día con conteo de caja, saldo esperado y resumen para WhatsApp" width="420" /> |

</div>

> Las capturas muestran la interfaz en español. Puntovivo permite cambiar entre
> español latinoamericano neutro e inglés por usuario.

## Estado actual

Puntovivo está en desarrollo activo. Condiciones de preparación:

| Etapa                      | Estado                              | Motivo                                                                                                                                                                                 |
| -------------------------- | ----------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Demostración de desarrollo | Lista                               | El núcleo minorista, personal, inventario por número de serie, importación inicial, privacidad, respaldos y operaciones pueden demostrarse y tienen pruebas automatizadas.             |
| Beta interna controlada    | Lista con verificaciones de release | Los releases de escritorio publicados requieren instalación limpia en equipos representativos, actualización mediante el actualizador de producción y rechazo de versiones anteriores. |
| Piloto minorista privado   | Aún no                              | Faltan contingencia fiscal, transmisión por proveedor certificado, evidencia final del recibo fiscal y validación de hardware POS físico.                                              |
| Venta en producción        | No                                  | Requiere certificación fiscal, evidencia legal de conservación, validación de hardware, alertas entregadas externamente, política de terminales de pago y un piloto observado.         |

El inventario canónico de capacidades, las validaciones externas pendientes
(certificación con proveedor fiscal, validación de hardware físico,
comprobaciones de release en equipos representativos y un piloto observado) y
la política de publicación están en
[docs/PROJECT-STATUS.md](docs/es/PROJECT-STATUS.md).

## Tecnologías

| Capa          | Elección                                                | Notas                                                                                |
| ------------- | ------------------------------------------------------- | ------------------------------------------------------------------------------------ |
| Escritorio    | Electron 45.8.2 + empaquetado con electron-builder      | SQLite usa un binario Node-API incluido por plataforma.                              |
| Web           | React 19 + Vite 8 + TypeScript 7 (API TS 6 para ESLint) | El navegador y el renderer de Electron comparten el código de la aplicación.         |
| API           | Fastify + tRPC 11                                       | `/api/trpc` es la API canónica de la aplicación.                                     |
| Base de datos | SQLite mediante better-sqlite3-multiple-ciphers         | SQLCipher está integrado; los modos de desarrollo pueden compartir una base cifrada. |
| ORM           | Drizzle                                                 | Las migraciones son la única vía de cambios de esquema.                              |
| Estado        | TanStack Query + Zustand                                | Se separan el estado del servidor y el de la interfaz.                               |
| Estilos       | Tailwind CSS v4 + CVA                                   | Consulte [docs/STYLING.md](docs/es/STYLING.md).                                      |
| Tiempo real   | SSE                                                     | `/api/realtime/*` sigue disponible para actualizaciones en vivo.                     |

<div align="center">

<img src="./docs/architecture.svg" alt="Arquitectura de Puntovivo" width="820" />

</div>

La aplicación de escritorio ejecuta `@puntovivo/server` en un hilo
`worker_threads` dentro de Electron; no inicia el servidor como un proceso hijo.

## Inicio rápido

### Requisitos

- Node.js `>=26.15.1`
- pnpm `11.29.1` mediante Corepack (Node 25+ ya no lo incluye: `npm install --global corepack`) o una instalación local compatible

```bash
git clone https://github.com/johnny4young/puntovivo.git
cd puntovivo
corepack enable
pnpm install --frozen-lockfile
./scripts/check-setup.sh
```

pnpm 11 bloquea los scripts de compilación de dependencias que no estén
permitidos. La lista está en [pnpm-workspace.yaml](./pnpm-workspace.yaml) y cubre
los componentes que aún tienen hooks de ciclo de vida: argon2 y esbuild.
better-sqlite3-multiple-ciphers v13 incluye binarios Node-API con integridad
verificada y su compilación implícita en pnpm se deniega explícitamente.
Electron 45.8.2, como todas las líneas desde la 42, no tiene hook de instalación:
Puntovivo instala su entorno de desarrollo cuando lo necesita, durante la
verificación previa de escritorio. Si la instalación muestra
`ERR_PNPM_IGNORED_BUILDS`, revise el paquete y registre una política explícita
true/false antes de instalar de nuevo.

### Ejecución

```bash
pnpm run dev:desktop   # web dev server + Electron desktop
# or
pnpm run dev:web-stack # web app + standalone backend, in the browser
```

En una instalación interactiva nueva, cree la empresa y su primer propietario
desde la pantalla de acceso. En web independiente, la creación solo se admite
desde el mismo equipo y requiere el código privado de instalación que muestra
el servidor. Si la base ya tiene propietario, use su cuenta real. Consulte
[la guía de acceso](./docs/es/LOGIN_GUIDE.md).

Las cuentas de prueba de desarrollo son opcionales y no sirven para recuperar
el acceso a una instalación real; consulte
[DEV-SEED.md](./docs/es/DEV-SEED.md#cuentas-de-prueba-y-aislamiento-entre-negocios).

## Comandos de desarrollo

Ejecute los comandos desde la raíz del repositorio.

| Tarea                                       | Comando                      |
| ------------------------------------------- | ---------------------------- |
| Entorno de escritorio                       | `pnpm run dev:desktop`       |
| Solo shell de Electron                      | `pnpm run dev:desktop-shell` |
| Solo aplicación web                         | `pnpm run dev:web`           |
| Web + backend independiente                 | `pnpm run dev:web-stack`     |
| Solo backend                                | `pnpm run dev:server`        |
| Detener procesos del lanzador de desarrollo | `pnpm run dev:stop`          |
| Idiomas de documentación                    | `pnpm run ci:docs`           |
| Validación CI web                           | `pnpm run ci:web`            |
| Validación CI del servidor                  | `pnpm run ci:server`         |
| Validación CI de escritorio                 | `pnpm run ci:desktop`        |
| E2E web                                     | `pnpm run test:e2e:web`      |
| E2E Electron                                | `pnpm run test:e2e:electron` |
| Compilar paquete de escritorio              | `pnpm run build:desktop`     |

Después de instalar, verifique el módulo nativo de SQLite con
`pnpm --filter @puntovivo/server run native:ensure:node` y
`pnpm --filter @puntovivo/desktop run native:ensure:electron`. Si alguno falla,
consulte [Solución de problemas](./docs/es/TROUBLESHOOTING.md#1-un-módulo-nativo-no-carga).

## Documentación

Comience por [docs/README.md (índice en español)](./docs/es/README.md). Resumen:

- [docs/PROJECT-STATUS.md](docs/es/PROJECT-STATUS.md): capacidades disponibles, brechas y preparación para releases.
- [docs/PILOT-7-DAYS.md](docs/es/PILOT-7-DAYS.md): guía de una página para evaluar Puntovivo en paralelo durante 7 días.
- [docs/HARDWARE-POS.md](docs/es/HARDWARE-POS.md): soporte de periféricos y matriz comunitaria de hardware probado.
- [docs/ARCHITECTURE.md](docs/es/ARCHITECTURE.md): estructura actual del sistema.
- [docs/TESTING.md](docs/es/TESTING.md): contrato de validación y verificaciones de candidatos a release.
- [docs/ENVIRONMENT_CONFIGURATION.md (español)](./docs/es/ENVIRONMENT_CONFIGURATION.md): referencia de variables de entorno.
- [docs/DESKTOP_RUNTIME_GUIDE.md](docs/es/DESKTOP_RUNTIME_GUIDE.md): entorno de ejecución de Electron.
- [docs/SECURITY.md (español)](./docs/es/SECURITY.md): autenticación, endurecimiento y política de auditoría.

## Contribuir

Las contribuciones son bienvenidas. Lea primero
[CONTRIBUTING.md (español)](./CONTRIBUTING.md) y el
[Código de conducta (español)](./CODE_OF_CONDUCT.md), y ejecute la validación de CI
del área modificada; las validaciones están en
[Verificaciones antes de abrir un PR](./CONTRIBUTING.md#verificaciones-antes-de-abrir-un-pr).

Todo cambio visible en la interfaz requiere además una comprobación en vivo de
web o Electron. Para preguntas de uso, pilotos en tienda o reportes de hardware
compatible, use [GitHub Discussions](https://github.com/johnny4young/puntovivo/discussions).
Para problemas de seguridad, consulte
[docs/SECURITY.md (español)](./docs/es/SECURITY.md); no abra un issue público para una
vulnerabilidad.

## Apoyar el proyecto

Si Puntovivo resulta útil para su negocio o equipo, puede apoyar su mantenimiento en [GitHub Sponsors](https://github.com/sponsors/johnny4young).

## Licencia

[GNU AGPLv3](./LICENSE) © Johnny IV Young Ospino. También disponible bajo [licencia comercial](./COMMERCIAL-LICENSE.es.md) para despliegues cerrados o SaaS.
