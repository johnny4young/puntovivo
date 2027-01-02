# Pruebas y validación de versiones

**Idioma:** Español · [English](../TESTING.md)

Este documento es el contrato de validación vigente: qué validación ejecutar para un cambio y qué demuestra cada suite. No es un registro de trabajo, y una ejecución aprobada anterior no valida el checkout actual.

## Validaciones obligatorias por workspace

Ejecute los comandos desde la raíz del repositorio.

| Área modificada                                                              | Comando obligatorio                             |
| ---------------------------------------------------------------------------- | ----------------------------------------------- |
| Contratos compartidos                                                        | `pnpm run ci:shared`                            |
| React o aplicación del navegador                                             | `pnpm run ci:web`                               |
| Fastify, tRPC, base de datos o servicios del servidor                        | `pnpm run ci:server`                            |
| Proceso principal de Electron o puente preload                               | `pnpm run ci:desktop`                           |
| Contrato crítico acotado del navegador                                       | `pnpm run test:e2e:web:critical`                |
| Inicio de sesión, ventas, inventario, importación o E2E del navegador        | `pnpm run test:e2e:web`                         |
| Ciclo de vida del renderer durante turnos largos o UI sensible a fugas       | `pnpm run test:e2e:web:soak`                    |
| E2E de arranque, IPC, respaldo o actualizador de Electron                    | `pnpm run test:e2e:electron`                    |
| Automatización de versiones                                                  | `pnpm run ci:release`                           |
| Ensayo de actualización, rechazo de versión anterior y restauración cifrados | `pnpm run rehearse:upgrade-recovery`            |
| Un ensayo de recuperación del escritorio empaquetado                         | `pnpm run rehearse:packaged-recovery -- <args>` |

Los comandos de CI de los workspaces incluyen comprobación de tipos, lint, pruebas, auditoría de dependencias y las mediciones de compilación o ejecución que correspondan a ese workspace.

Ejecute `ci:web`, `ci:server` y `ci:desktop` una después de otra en el mismo host: incluyen perfiles de rendimiento de tiempo real, y superponerlas informa regresiones falsas.

## Ejecuciones enfocadas y comprobación de sesión por HTTP

La mayoría de las pruebas del servidor llama a los routers mediante `appRouter.createCaller(...)` sobre una base SQLite en memoria, así que no requieren un servidor en ejecución. Durante el desarrollo, pase un filtro de nombre de archivo después del nombre del script. No agregue `--` antes del filtro: Vitest lo ignora y ejecuta toda la suite.

```bash
pnpm --filter @puntovivo/server run test sales --reporter=dot
pnpm --filter @puntovivo/server run test purchases --reporter=dot
pnpm --filter @puntovivo/server run test dashboard sync --reporter=dot
```

Una ejecución enfocada no reemplaza la validación del workspace correspondiente.

Para comprobar la sesión por cookies sobre HTTP contra un servidor de desarrollo en ejecución, inicie sesión con una [cuenta de prueba sembrada](DEV-SEED.md#cuentas-de-prueba-y-aislamiento-entre-negocios). La API recibe JSON simple, sin sobre de transformador:

```bash
# 1. Log in; the jar receives the puntovivo_refresh and puntovivo_csrf cookies
curl -i -c cookies.txt \
  -X POST "http://localhost:8090/api/trpc/auth.login?batch=1" \
  -H "Content-Type: application/json" \
  -d '{"0":{"email":"<email>","password":"<password>"}}'

# 2. Refresh, sending the puntovivo_csrf value from the jar as a header
curl -i -b cookies.txt -c cookies.txt \
  -X POST "http://localhost:8090/api/trpc/auth.refresh?batch=1" \
  -H "x-csrf-token: <puntovivo_csrf value>" \
  -H "Content-Type: application/json" \
  -d '{}'
```

La renovación falla sin el encabezado `x-csrf-token` correspondiente.

## Requisito de UI en ejecución

Todo cambio visible para el usuario también exige un smoke con el destino en ejecución. El smoke debe:

1. navegar a la superficie afectada;
2. comprobar el resultado visible o el recorrido persistido;
3. revisar consola del navegador y errores de página no capturados;
4. capturar una imagen cuando cambió el comportamiento visual;
5. ejercitar también Electron cuando el cambio cruza el límite de preload o proceso principal.

Las pruebas de componentes por sí solas no demuestran montaje de rutas, localización empaquetada, invalidación de caché del cliente ni recorridos completos contra el backend.

## Informe de fallos

Registre comando exacto, runtime, sistema operativo, prueba fallida y si el fallo provino del código del proyecto o del entorno de ejecución. No informe una validación aprobada cuando se omitió, interrumpió o reemplazó por una prueba de menor alcance.

## Detalle de las validaciones por workspace

`ci:release` incluye los contratos del veredicto de confianza de distribución y del resolvedor del binario empaquetado mediante `test:release-script`. La automatización de versiones de las pull requests se ejecuta cuando cambia cualquiera de esas pruebas o su implementación, mediante el filtro existente de rutas `scripts/**`. Ambos contratos usan resultados inyectados de herramientas de confianza y fixtures temporales de la distribución de ejecutables; no firman, notarizan, ejecutan ni certifican un distribuible real. La confianza real del sistema operativo y la ejecución empaquetada siguen requiriendo las comprobaciones del candidato a versión que se indican más adelante.

Una prueba de registro en `scripts/ci-path-filters.test.mjs` falla cuando un archivo `scripts/*.test.mjs` o `scripts/*.test.mts` no se ejecuta desde una validación alcanzable por algún job de CI, para que una prueba nueva de scripts no omita CI silenciosamente.

### Aislamiento de la suite web del navegador

Los comandos web de Playwright compilan el servidor antes de la configuración global. Esa configuración inicializa `packages/server/data/local.db`, sin cifrar y propiedad de la suite, mediante las migraciones y la semilla predeterminada del servidor; luego prepara las identidades E2E. Esto funciona en un checkout nuevo sin depender del tiempo de arranque del servidor ni de la base compartida de un desarrollador. Playwright inicia su propio servidor independiente `device_local` en loopback, en el puerto 8090, y el renderer Vite en `http://localhost:5173` de manera predeterminada; el modo Hub heredado o los ajustes de enlace LAN no pueden modificar ese servidor. Ambos procesos hijos propios usan explícitamente el modo de desarrollo para este fixture en texto plano, aunque el shell del operador indique producción; el arranque independiente en producción sigue requiriendo SQLCipher. Playwright no reutiliza un listener existente ni ejecuta el lanzador de desarrollo, que podría detener la aplicación de otro worktree en el puerto 3000. Una colisión de puertos hace fallar la ejecución en vez de tomar prestado otro proceso. Conserve el contrato configurado de dos workers y cero reintentos de la suite completa; el subconjunto crítico acotado sigue siendo serial en CI.
La suite también falla antes de abrir el navegador si el `.env` local seleccionado por el servidor define `PUNTOVIVO_DB_KEY`: el fixture en texto plano no debe tomar silenciosamente la configuración SQLCipher de un operador. Ejecute esa validación en un worktree limpio en lugar de debilitar la política de cifrado independiente.
`PUNTOVIVO_E2E_API_ORIGIN` permite seleccionar otro puerto de backend propio. Debe ser un origen HTTP en `localhost` o `127.0.0.1`, con un puerto explícito no predeterminado distinto del puerto web dedicado 5173, y sin credenciales, ruta, consulta ni fragmento. El renderer, la sonda de salud, el enlace del backend y las sondas directas HTTP/CLI usan ese mismo puerto. El origen web propio usa el nombre de host de la API en el puerto 5173 para que las cookies estrictas de renovación sobrevivan a la navegación completa; no se flexibiliza la política de cookies de producción. Los valores de reemplazo no válidos fallan antes de iniciar cualquier servicio de prueba.

### Control incremental de tipos de pruebas del servidor

`ci:server` ejecuta la comprobación de tipos del servidor de producción y luego una comprobación independiente de tipos de pruebas mediante `packages/server/tsconfig.tests.json`. La configuración de pruebas conserva toda la rigurosidad de producción, amplía `rootDir` solo lo necesario para incluir los fixtures importados por el servidor y expone la biblioteca ES2024 implementada por el runtime obligatorio Node 26. No amplía la configuración de compilación de producción.

La suite actual tiene una línea base versionada de 227 diagnósticos en 111 archivos. `test-typecheck-baseline.json` registra los conteos por archivo y código de diagnóstico, no por número de línea. Los metadatos no válidos, contadores no enteros y totales incoherentes se rechazan antes de la comparación, al igual que los diagnósticos sin ubicación o de `tsconfig` y la salida del compilador no reconocida, porque pueden detener u ocultar toda la comprobación. Un par nuevo de archivo/código o un conteo mayor falla; un diagnóstico resuelto también falla hasta que se reduzca deliberadamente la línea base. Esto evita deuda nueva y garantiza que las mejoras no dejen una tolerancia obsoleta. Después de revisar la salida sin procesar del compilador, los mantenedores pueden regenerar la instantánea reducida con `pnpm --filter @puntovivo/server run typecheck:tests:update`; CI nunca la actualiza automáticamente. Superar este control significa que no se agregó deuda de tipos respecto de la instantánea, no que todas las pruebas del servidor estén libres de errores de tipos.

### Umbrales de cobertura del servidor

`pnpm --filter @puntovivo/server run test:coverage`, que ejecuta `ci:server`, exige los umbrales V8 declarados en `packages/server/vitest.config.ts`: mínimos de sentencias, ramas, funciones y líneas de **85%, 76%, 82% y 87%**, respectivamente. Los umbrales conservan aproximadamente entre 1.6 y 2.4 puntos porcentuales de margen respecto de mediciones repetidas del backend con el mismo alcance (aproximadamente 87%, 78.4%, 84% y 88.6%), suficientes para absorber variaciones entre ejecuciones y detectar una regresión real. Súbelos cuando aumente la línea base medida; no los reduzcas sin una justificación documentada.

El alcance medido incluye cada archivo fuente del servidor que carga la suite, excepto archivos de prueba, migraciones generadas, `src/standalone.ts`, el directorio `scripts/` a nivel del paquete y archivos de configuración. La configuración no define `coverage.include`, por lo que un módulo que ninguna prueba importa queda fuera del denominador en lugar de contarse como no cubierto: los umbrales detectan regresiones en el código ejercitado, no en un archivo nuevo sin pruebas. Las CLI de desarrollo probadas dentro de `src/scripts/` forman parte del agregado. Un agregado aprobado no demuestra que estén cubiertas todas las rutas de tenant, fiscales o de rollback; las pruebas enfocadas en invariantes siguen siendo obligatorias para esos cambios.

### Guardas del snapshot de migraciones

`meta/` contiene solo `_journal.json` y el `latest_snapshot.json` canónico ([ADR-0041](./architecture/0041-single-canonical-drizzle-snapshot.md)). Cuatro chequeos lo mantienen de acuerdo con el esquema y el SQL:

- `scripts/check-migration-chain.mjs` y sus pruebas (`ci:shared`): el journal y los archivos SQL coinciden uno a uno, y `meta/` no contiene nada más.
- `schema-snapshot-drift.test.ts` (`ci:server`): comparar `schema.ts` con `latest_snapshot.json` mediante `drizzle-kit/api` produce cero sentencias.
- `schema-vs-effective-db.test.ts` (`ci:server`): el SQL aplicado a una base vacía coincide con el snapshot.
- `packages/server/scripts/generate-migration.test.mjs` (`ci:server` y `ci:desktop`, así que también corre en Windows): adopción, promoción, rechazos que dejan `meta/` sin cambios (incluido un snapshot cuyo contenido cambia objetos que su SQL nunca nombra) y una ejecución real de `drizzle-kit` cuyo diff de snapshot con `--custom` es de dos líneas.

## Concurrencia de fixtures del servidor

El ejecutor Vitest del servidor usa como máximo cuatro workers y nunca supera el valor predeterminado de Vitest de uno menos que el paralelismo disponible de la CPU. Cada worker migra repetidamente fixtures de SQLite y ejecuta hashing nativo de contraseñas; multiplicar ese trabajo por los núcleos del host puede agotar la memoria o el tiempo de comprobaciones de ciclo de vida que, por lo demás, están acotadas. Esto controla únicamente la concurrencia de los fixtures: no se flexibiliza ninguna suite, aserción, umbral de cobertura ni tiempo límite. Los perfiles estrictos de rendimiento siguen ejecutándose por separado, sin superponerse con otras validaciones de los workspaces. Las comprobaciones del ciclo de vida del llavero separan el reinicio, el reemplazo y cada contrato de entrada no válida, en lugar de incluir cinco arranques del servidor en el presupuesto de una sola prueba.

## Shell adaptable del operador

`e2e/web/header-responsive.spec.ts` ejercita tenants reales y aislados con nombres largos de empresa, sede y empleado en inglés y español. Comprueba los controles del encabezado a 320, 390, 640, 768, 1024, 1280, 1440, 1536 y 1920 píxeles CSS, incluido el cierre del menú de cuenta con Escape y la restauración del foco, la selección de sede y su persistencia tras recargar, el desbordamiento horizontal y la accesibilidad con axe. La selección de idioma y sede sigue disponible en pantallas estrechas; la búsqueda compacta conserva su nombre accesible y atajo de teclado. Las regresiones de componentes también cubren el cierre al pulsar fuera sin quitarle el foco al control seleccionado.

## Regresiones de lease y persistencia del outbox

Las pruebas del núcleo y del worker rechazan tenants/tokens incorrectos, éxito/fallo tardío y reactivación de estados terminales. Las pruebas concretas de alertas operativas recuperan un lease vencido mientras HTTP está en curso y conservan al ganador junto con el historial del intento interrumpido. Un fallo de metadatos inducido por un trigger demuestra que la evidencia del intento final y la confirmación se revierten juntas.

`fiscal-worker-lease.test.ts` usa el worker real y SQLite para demostrar que los resultados tardíos aceptados/recuperables/permanentes no pueden modificar el documento, CUFE, evento aceptado ni metadatos; un fallo local de SQL no puede convertirse en un rechazo fiscal; y los errores opcionales de eventos/metadatos no provocan un segundo envío al proveedor. Las pruebas de webhooks cubren pérdida del lease durante DNS, respuestas HTTP tardías y conservación del éxito por suscriptor entre reintentos. Los efectos sobre proveedores externos e impresoras siguen siendo de entrega al menos una vez, no una entrega exactamente una vez certificada.

## Contratos de perfiles verticales y medida variable

Ferretería y carnicería reutilizan el núcleo transaccional minorista, pero agregan evidencia de configuración explícita y acotada:

- las pruebas compartidas fijan los seis ID de perfil, las cinco plantillas de producto solo para formularios, el fallo de resolución de unidades sin modificar el catálogo, el mapeo GS1 histórico, los prefijos configurables/ignorados y el mínimo operativo de UI de `0.001`;
- las pruebas del router de presets de módulos aplican ferretería y luego carnicería con sobres de comando nuevos y comparan cada categoría, producto y unidad del tenant antes y después, conservando los ajustes de IA e integraciones fuera del parche;
- las pruebas de escáner/parser/router cubren filas predeterminadas, mapas tipados de prefijos, rechazo de solapamientos/valores vacíos/fuera de rango, `gs1Scheme: none`, filas heredadas corruptas, política de checksum y significados distintos del mismo código en dos sedes sin filtraciones entre tenants; los kilogramos de balanza requieren una unidad base de masa explícita, se convierten mediante su factor de referencia en gramos y se vuelven a comprobar contra la política de enteros/fracciones/mínimo/paso del producto antes de entrar al carrito. Los códigos de medida variable no pueden resolver un código de barras de empaque, y las etiquetas de solo precio se rechazan de forma segura para productos fraccionarios que requieren un payload de peso. Si falta una sede activa se deshabilita la decodificación embebida en vez de aplicar una suposición global del tenant;
- las regresiones de venta, compra, pedido, política de fracciones, unidades alternativas y carrito conservan un milésimo exacto en lugar de redondearlo a una cantidad centesimal; varias etiquetas de peso se acumulan, los empaques enteros con precios distintos conservan claves independientes exactas en el carrito y las líneas duplicadas de producto/unidad sobreviven a un recorrido real crear→suspender→retomar en el servidor. El dinero sigue redondeándose mediante el contrato independiente de dos decimales;
- las pruebas del modal de producto y del formulario de periféricos exigen un clic explícito en la plantilla, resolución de unidad física activa, conversión de masa positiva, fallback de Tier 2/Tier 3, coherencia inmediata del perfil confirmado, controles tipados de roles 20–29 y prevención de un mapa de prefijos vacío. Las regresiones del omnibox también demuestran que se aplica el nivel existente del cliente cuando Ventas no está montado, mientras los precios reemplazados por GS1 siguen congelados. La integración de cobro rechaza un precio fuera de catálogo de un cajero sin `sale_price_override`, rechaza una autorización después de que cambie el precio exacto, la consume una vez, emite la auditoría inmutable del cambio y repite el mismo límite para un borrador congelado mostrado después de retomarlo. La comprobación previa propiedad del servidor cubre precios exactos de catálogo, cambios remotos del catálogo, borradores congelados y una sonda de producto de otro tenant; una regresión de componente demuestra que su acción sigue visible aunque los metadatos locales del catálogo indiquen que la línea no cambió. Un smoke en navegador real y aislado agrega primero la línea, modifica después el catálogo persistido y observa la acción de autorización exigida por el servidor en el panel de cobro abierto del cajero, sin errores del cliente;

La certificación física de escáner y balanza, la conformidad de etiquetas por país, la metrología legal y la certificación de línea de producción quedan fuera de estos contratos de software.

## Contratos del servicio de restaurante

La calificación de restaurante trata el flujo de mesas como una máquina de estados respaldada por ventas:

- las pruebas de integración del servidor abren cuentas con callers reales de tRPC y sobres de comando, y luego inspeccionan las filas persistidas de venta, existencias, auditoría, servicio, cuenta, comensal, tiempo de comida, ronda, línea, modificador y compatibilidad KDS. Repetir un sobre fijo debe devolver la misma venta y crear una sola vez cada nodo del grafo;
- la capacidad, cantidad establecida de invitados, cantidad de comensales activos, sede de la mesa, estado del módulo, límites de solicitud de 100 cuentas/200 líneas/20 modificadores y límites de proyección del servicio de 1,000 líneas/4,000 modificadores fallan antes de confirmar un grafo parcial. Una apertura rechazada demuestra rollback de venta, consecutivo y existencias. Las pruebas de catálogo de mesas ejercitan paginación estable y rechazan atómicamente una mesa activa que supere el límite por sede, incluida la reactivación de filas archivadas;
- varias cuentas siguen visibles en una misma mesa. Completar y descartar cierran solo su cuenta, y el servicio se cierra tras la última cuenta abierta. Las pruebas de división en una mesa conservan nivel de precio, tiempo de comida, ronda, modificadores, identidad compatible del comensal, existencias y alcance de tenant/sede; concilian proporcionalmente descuentos de cabecera, propinas, cargos de servicio, totales y pagos provisionales, y rechazan borradores indivisibles de fidelización/crédito de tienda. Las pruebas de cambio de mesa conservan el servicio y sus comensales para una cuenta única y rechazan servicios de origen con cuentas compartidas, destinos ocupados y asignación implícita del grupo entre mesas;
- una regresión de reanudación competitiva ejecuta dos intenciones de comando distintas contra una venta suspendida y permite exactamente una transición y una fila de auditoría. Un recorrido independiente con dos cajeros lista, retoma, vuelve a aparcar y liquida una cuenta normalizada en la misma sede, manteniendo privados los borradores minoristas no relacionados; las aserciones de recibo y auditoría distinguen a quien abrió la cuenta del cajero que la liquida. Las regresiones de archivo/actualización de mesas ejecutan sus guardas de servicio abierto bajo el mismo bloqueo inmediato de escritura. Las pruebas de alternancia de módulo y presets demuestran que `dine-in` no se puede deshabilitar mientras quede trabajo de mesa normalizado o heredado;
- las pruebas de migración actualizan desde la entrada anterior del journal, adoptan borradores de mesas activas incluidas filas ya retomadas, dejan intactos los borradores de mesas archivadas y el historial completado, fijan de forma segura el delta de modificador de compatibilidad, verifican claves foráneas, conservan la cancelación de borradores históricos sin sesión de caja y demuestran idempotencia al reiniciar;
- las pruebas de componentes de pedidos por voz ejercitan entrada manual y por voz, modificadores estructurados, notas, selección de comensal/tiempo, supresión de doble clic, recuperación de fallos de comando, todas las cuentas abiertas, bloqueo del conteo de invitados, bloqueo completo del editor mientras el comando atómico de apertura está pendiente, capacidad, controles de módulo/sesión, estados seguros de carga/error/vacío, metadatos de accesibilidad EN/ES, paridad táctil/móvil y todas las proyecciones de inventario, producto, movimiento y serie invalidadas tras confirmar una reserva. Las pruebas del POS tradicional cubren aparcado genérico y selección explícita de mesa sin usar silenciosamente la capacidad como tamaño del grupo. Las pruebas de POS Touch congelan el nivel de precio seleccionado, bloquean todo el ticket durante la liquidación y demuestran que la hidratación tardía de productos no puede entrar al ticket liquidado ni al siguiente. Las pruebas del panel de borradores fijan filtrado por sede activa, paginación completa del servidor, reinicio/ajuste de página al cambiar sede o cantidad de resultados, recuperación explícita de la reclamación activa de un actor y controles de descarte alineados con la propiedad. Las pruebas de la página de mesas demuestran búsqueda literal del servidor, consulta completa y acotada del plano y recuperación tras archivar la única fila de una página final. La cobertura de rutas demuestra que Mesero Móvil no puede montarse sin su módulo de superficie y `dine-in`. Las pruebas de reanudación cubren fallo local de hidratación, resuspensión compensatoria, exigencia de bloqueo de actor frente al creador obsoleto, recuperación de una reclamación minorista nueva, aparcado atómico global del actor antes de cerrar sesión, aparcado local del dispositivo antes del cambio de personal, cercado por generación de dispositivo del cajero anterior, rollback por invalidación de sesión dentro de la transacción, rechazo de módulo deshabilitado en rutas heredadas de mesas, rechazo de toma de registro por sesión obsoleta, limpieza global de enlaces de dispositivo tras cierre de sesión/rotación de contraseña, conservación tras fallo de cierre de sesión/expiración de autenticación, aislamiento de actores, rollback transaccional y una advertencia honesta cuando también falla la compensación. La cobertura de migración demuestra que los borradores activos heredados se aparcan sin inventar propietario;
- el recorrido local de Playwright crea una mesa física desde la UI administrativa, abre una cuenta de dos comensales desde Mesero Móvil con asiento, tiempo de comida, nota de cocina y modificador con precio, verifica el grafo SQLite congelado, lo recarga, retoma el borrador en la caja estándar, lo liquida y confirma el cierre final de cuenta y servicio. El recorrido correspondiente de Electron repite ese ciclo contra el renderer con sandbox, servidor Fastify en el mismo proceso y base cifrada aislada. Ambos exigen un canal limpio de errores del cliente y conservan capturas de apertura/liquidación. Estos recorridos demuestran la ruta implementada de UI en inglés; la paridad de textos EN/ES sigue cubierta por pruebas de componentes y contratos de idioma, sin presentarse como una prueba bilingüe real con operadores. Las pruebas unitarias y de integración en memoria no sustituyen estas validaciones con destinos en ejecución.

Los contratos durables de cocina pertenecen a `kds.test.ts`, `kds-configuration.test.ts`, `kds-worker.test.ts`, `kds-upgrade.test.ts` y `kds-migration-adoption.test.ts`. Ejercitan atomicidad venta/cocina, versiones observadas, alcance de tenant/sede, evidencia heredada y recuperación de fallos sin convertir una invalidación entregada al menos una vez en otro ticket de preparación.
`e2e/web/kds-durable.spec.ts` configura y realiza pedidos estructurados desde la UI, concilia instantáneas/eventos persistidos, cubre recarga EN/ES y demuestra que una segunda cocina ya abierta recibe configuración sin recargar. El mismo recorrido realiza un escaneo axe AA, desconecta la red real del navegador, exige deshabilitar los controles de preparación sin escrituras en cola y retoma el estado persistido tras reconectar. El recorrido de restaurante de Electron también configura el enrutamiento, prepara/recupera/reenvía un ticket, recarga y liquida sin otro ticket de cocina. Son contratos de software; la entrega física a pantallas/impresoras y las pruebas humanas de cocina siguen siendo evidencia externa.

La cobertura de integración fiscal demuestra que las ventas completadas nuevas y retomadas insertan una intención de emisión congelada antes de confirmar el resultado del sobre de comando. Una prueba de reinicio se detiene antes del hook posterior al commit, cambia etiquetas del comprador y catálogo y verifica que la recuperación del worker materializa y acepta exactamente un documento con las instantáneas de la venta y avanza la numeración una vez. Una prueba independiente de fallo recupera una reclamación `materializing` vencida. La cobertura de migración demuestra que `0063` agrega una tabla vacía de intenciones sin inventar obligaciones de ventas históricas. Otras regresiones usan el mock colombiano real para recuperar notas crédito por anulación y devolución parcial tras fallar una reclamación posterior al commit, conservan comprador/moneda/idioma originales y mantienen visibles las obligaciones normalizadas de devolución al cerrar caja. Esperar dependencias no agota los reintentos transitorios. Los descuentos fraccionarios nuevos/de borrador usan exactamente el redondeo transaccional que parte del bruto. Las pruebas de operaciones cubren listado de intenciones por tenant, reverificación auditada solo para administradores, motivos seguros y acceso más allá de las primeras veinte filas. Un recorrido bilingüe real del navegador vuelve a comprobar una obligación bloqueada, verifica en SQLite su payload sin cambios y única entrada de auditoría y recarga el estado bloqueado visible sin inventar un documento fiscal. Su fixture modela una venta ya confirmada vinculada a una sesión y movimiento de caja; no demuestra aceptación del proveedor.

El recorrido real de Companion comienza en su entrada protegida, comprueba que iniciar y volver a iniciar sesión nunca soliciten consultas amplias de dashboard/operaciones/cierre diario y demuestra limpieza sin conexión y renovación SSE después de que el gerente firme un cierre. Las regresiones del carrito también requieren renovación autoritativa para reclamaciones existentes del mismo dispositivo y de dispositivos remotos sin duplicar el workspace.

## Contratos de comandos de compras y sede de movimientos

El límite de compras tiene regresiones enfocadas más allá del CRUD habitual del router:

- repetir sobres fijos de creación de compras y pedidos devuelve el resultado canónico persistido y crea exactamente un efecto de agregado/auditoría/cabecera de outbox; los efectos de outbox de líneas de pedido aparecen una vez por línea persistida, sin duplicarse por repetición;
- un fallo forzado en la escritura de éxito de idempotencia revierte juntas las filas de compra, numeración, existencias, movimientos, auditoría y outbox;
- una segunda conexión SQLite mantiene `BEGIN IMMEDIATE` para demostrar que `COMMAND_DATABASE_BUSY` es seguro para presentar, no deja reserva ni escritura de dominio parciales y permite que el mismo sobre exacto tenga éxito una vez después de liberar el bloqueo;
- una fila abandonada en procesamiento conserva su propietario antes del límite del lease de 60 segundos, se puede recuperar en ese límite, rechaza que su propietario obsoleto la complete y no puede borrar al propietario que confirmó después de la instantánea del lector de toma de control;
- las regresiones del renderer demuestran que clics concurrentes, reintentos automáticos y reintentos posteriores del usuario tras resultados inciertos de transporte/ocupación reutilizan un sobre, mientras un rechazo terminal explícito del servidor cierra esa identidad;
- la migración `0050` actualiza una base `0049`, completa solo movimientos cuya sede de venta/sesión de caja, compra, devolución de compra o inventario inicial es autoritativa, conserva nulo el historial ambiguo y aprueba comprobaciones de claves foráneas e índices; y
- las consultas de inventario demuestran filtrado de sede seguro por tenant y la regresión web demuestra que los operadores pueden pasar de la vista de sede activa a todas las sedes más la evidencia histórica sin atribución.

## Contratos de conteo físico exacto

Las regresiones de integración de conteo por identidad cubren ocultamiento ciego de series, asignación exacta de lotes, diferencias opuestas con cantidad neta cero, rechazo de identidades desconocidas/ajenas, exclusión de series reservadas, ABA de custodia frente a ACK real de sincronización, procedencia de series faltantes/redescubiertas, conservación de lotes bloqueados y rollback cuando falla el outbox transaccional. Un lote activo contado a cero pasa a agotado; redescubrirlo requiere cuarentena en vez de devolverlo silenciosamente a la venta. El fixture de actualización aplica el journal anterior tanto a archivos cifrados como de texto plano y verifica adopción aditiva, reclasificación del outbox histórico pendiente, revisiones independientes de custodia y persistencia tras reabrir.

`e2e/shared/inventory-identity-count-journey.ts` ejecuta la UI real en web y Electron: recibe y pone en cuarentena lotes de farmacia, guarda conteos exactos entre recargas, revisa y aprueba diferencias opuestas entre lotes, recibe existencias serializadas, registra una unidad faltante, la redescubre y recarga el lado de lectura EN/ES. Las respuestas reales de conteo no deben contener códigos de serie no escaneados. El wrapper web además lee SQLite para conciliar custodia final de lotes, estado de series y garantía original. Las identidades iniciales de acceso se aprovisionan con fixtures; esto no demuestra onboarding de primer uso, instalación firmada, escáner físico ni certificación regulatoria.

## Contratos de compras de lotes exactos y transformaciones

La matriz de compras por lote ejercita compra directa, recepción de pedido, devolución a proveedor, anulación de compra, transferencia inmediata, transferencia diferida, recepción con diferencias y anulación de transferencia con lotes concretos en lugar de atajos de saldo agregado. Demuestra requisitos de asignación completa, topes por procedencia de compra, aislamiento de tenant/sede, conservación de vencimiento y cuarentena, costo ponderado congelado, rollback de devolución a proveedor y anulación de compra ante variaciones de costo, reversión exacta de capa de destino, repetición, rollback y coherencia de movimiento/auditoría/sincronización. Las pruebas de reposición también demuestran que una falta de producto con seguimiento por lote puede crear un borrador solo de cantidades, mientras su recepción posterior sigue bloqueándose de forma segura sin identidad física. Las observaciones escalares siguen rechazadas para líneas de conteo con seguimiento de identidad.
Las regresiones de custodia diferida despachan todo el saldo ordinario y demuestran que el seguimiento de existencias, lotes y series no puede cambiar solo porque ambas sedes ahora indican cero. Los metadatos de servicio corrompidos directamente provocan rechazo seguro en creación, recepción y anulación de transferencias sin cambiar saldos ni estado del ciclo de vida; restaurar el modo de inventario ordinario permite completar la misma operación exactamente una vez. Las regresiones de lectura de compras además agotan existencias ordinarias, trasladan un lote comprado, cambian una serie de origen a un producto ajeno y devuelven otra serie para demostrar que `remainingQuantity` puede seguir positiva mientras `returnableQuantity` sigue la evidencia física actual. Las opciones de lote exacto se fijan por separado en cero tras cambios de seguimiento, transferencia, anulación, cambio de identidad o recepción con costo combinado, para que un control de asignación hijo no contradiga su procedencia congelada ni el presupuesto seguro de la línea.

La matriz de transformaciones cubre ciclo de recetas globales y de sede, conflictos optimistas, elegibilidad de productos solo de existencias, coincidencia exacta de líneas de receta, insumos ordinarios y multilote, lotes nuevos de salida, roles principal/subproducto/remanente, desperdicio multilote, asignación del último centavo de costo, cantidades fraccionarias, existencias insuficientes y no vendibles, aislamiento de tenants, repetición concurrente, rollback transaccional y anulación protegida antes y después de consumir salidas o cambiar costos. Una regresión de costos divergentes demuestra que los insumos ordinarios se valoran desde `initialCost`, cada salida actualiza `cost` e `initialCost` independientemente, el KPI/listado de inventario usa la base resultante y una anulación sin cambios posteriores restaura ambos exactamente. Las regresiones web crean y editan recetas más allá de la primera página del catálogo, conservan alcance global, ejecutan lotes exactos, muestran detalle congelado, presentan errores de lectura sin estados vacíos contradictorios, ocultan diagnósticos internos del transporte de detalle de compra y construyen payloads de compra/transferencia conscientes de lotes. Las regresiones de detalle de compra y modal de devolución rotulan explícitamente la cantidad física y deshabilitan un lote agotado en lugar de ofrecer como existencias la cantidad recibida no devuelta. La regresión del modal de detalle también fija una ventana de frescura cero para que cerrar, modificar inventario y reabrir no reutilice una instantánea de retornabilidad de cinco minutos; los controles de débito en caché siguen bloqueados de forma segura durante la renovación.

El recorrido real del navegador crea dos productos con lotes, recibe un lote concreto del proveedor y abre primero la compra cuando sus cuatro unidades son retornables. Mantiene esa consulta en caché en la misma SPA, ejecuta una receta de 4 a 3, comprueba directamente en SQLite las filas y saldos congelados, exige el costo dual persistido de la salida y una contribución de valoración de COP 10,000 y concilia el KPI visible de todo el tenant con la base. Antes de que venza la ventana global de caché de cinco minutos, cambia al español mediante el control de idioma en vivo y reabre la misma compra por número. Exige una lectura nueva con cero unidades retornables, cantidad recibida y vencimiento conservados, estado actual del lote y ninguna acción de devolución a proveedor. Luego recarga la UI y reabre la evidencia de transformación. El recorrido de Electron repite la ruta del operador mediante el servidor integrado, cierra y vuelve a iniciar sesión y demuestra que la instantánea de lote/costo y la valoración visible siguen disponibles en la base cifrada de escritorio. Ambos recorridos fallan ante errores de consola, página, transporte o proceso de Electron.

La evidencia enfocada canónica es `packages/server/src/__tests__/lot-procurement-transfers.test.ts`, `packages/server/src/__tests__/inventory-transformations.test.ts`, las suites existentes de compra/pedido/conteo y las pruebas de componentes correspondientes de compra, pedido, transferencia, editor de lotes y transformación, además de `e2e/web/inventory-transformations.spec.ts` y `e2e/electron/inventory-transformation.spec.ts`. La migración `0056` está cubierta por validaciones de base nueva, actualización histórica, claves foráneas, índices, paridad del journal y adopción heredada. La forma deliberadamente limitada de adopción solo de compras fija `0056` únicamente cuando no existe ningún destino de lote, devolución, transferencia o transformación; una base mixta o parcialmente materializada mantiene pendiente la migración y falla de forma segura en vez de declarar completo un esquema incompleto.
[ADR-0018](architecture/0018-lot-procurement-and-transformations.md) define el límite durable y sus limitaciones externas reales.

## Contratos de conversión de cotizaciones y cuentas por pagar a proveedores

Las pruebas de conversión de cotizaciones ejercitan la transacción real de venta. Las regresiones del servidor fijan estado aceptado y no vencido, comparación de instantes ISO, paridad de tenant/sede/cliente/nivel/moneda y líneas exactas, migración de instantáneas de unidad, rollback ante cambios y un ganador bajo conversión concurrente. El recorrido del navegador acepta una cotización, abre su POS con términos bloqueados, la cobra una vez, demuestra un único débito de inventario, recarga y lee la venta vinculada autoritativa.

Las pruebas de cuentas por pagar fijan saldos iniciales explícitos, vínculos a compras completadas, dinero de dos decimales, fechas y orden del calendario del tenant, asignaciones completas, la ecuación `invoices - payments - credits = outstanding`, antigüedad, orden del estado de cuenta, conciliación de caja para pagos en efectivo, drenaje de sincronización admitida, repetición y rollback de sobres de comando, guardas de rol y aislamiento de tenants. El recorrido real del gerente registra una factura y monto inicial, asigna un crédito y pago empezando por lo más antiguo, llega a cero, recarga la cuenta y concilia los totales SQLite. Nunca recibe controles CRUD de proveedores.
El recorrido bilingüe del selector de compras siembra independientemente 101 compras sin facturar, encuentra la más antigua por paginación y búsqueda literal, conserva la selección y monto, registra su factura, recarga y concilia su vínculo exacto a compra/sede en SQLite. La respuesta sigue acotada a 25 filas.

Las regresiones monetarias mantenidas incluyen tres devoluciones sucesivas de un centavo contra tres pagos divididos (incluida repetición), particiones aleatorias de asignación de centavos enteros y aserciones de margen fechadas tras comandos reales de cobro/devolución. Los casos bilingües del libro de clientes rechazan ajustes que redondean a cero sin persistir una fila, muestran errores traducidos, se recuperan con un monto válido y recargan la entrada aceptada del libro. Las respuestas de validación esperadas se comprueban específicamente; los rechazos no manejados son fallos.

`scripts/e2e-baseline-cleanup.test.mjs` protege la repetibilidad de esos recorridos: los hijos restrictivos de AP y cotización-venta, más sus filas de sincronización AP, se eliminan antes de los padres E2E desechables, mientras usuarios de plantilla, datos del operador y otros tenants quedan intactos. Cada tenant E2E aislado comienza también sin sincronización en cola ni conflictos sin resolver: de otro modo una fila antigua de outbox cuya entidad desechable se eliminó se enviaría automáticamente y produciría un conflicto falso en el siguiente recorrido. Las reglas de promoción, instantáneas restrictivas de líneas de venta, filas de auditoría y vínculos lógicos de sugerencias de vencimiento se eliminan antes de su producto, cliente o actor desechable. El reinicio está acotado por tenant, es idempotente y tiene cobertura contra eliminación entre tenants. Esta limpieza de fixtures no es una ruta de eliminación de producción.

## Límites actuales de extremo a extremo

La suite del navegador cubre la ruta monetaria crítica del comercio minorista y los recorridos administrativos, incluidos autenticación, controles por rol, ventas, devoluciones normalizadas, anulaciones, compras, transferencias de inventario, sesiones de caja, importaciones, aprobaciones, prevención de pérdidas, asistencia del personal, variantes, series y firma del cierre diario.

La matriz del servidor de devoluciones normalizadas demuestra por separado cantidades parciales sucesivas, conciliación del último centavo de impuestos y pagos, recuperación exacta de lotes/series, reducción de saldo a crédito, emisión de crédito de tienda, vínculo de cambios, protección concurrente de la última unidad, repetición idempotente, aislamiento de tenant/sede y compatibilidad de migración. Los recorridos de reembolso de navegador y Electron seleccionan las líneas restantes desde el compositor real de devoluciones y verifican existencias restauradas y evidencia inmutable de auditoría de actor/motivo tras volver a autenticarse. Una regresión real independiente del navegador crea una venta con tarjeta, convierte sus filas de pago a la forma heredada admitida, registra la referencia requerida del proveedor desde el compositor, verifica en SQLite la asignación externa normalizada y recarga el ticket reembolsado. Esas pruebas no implican ejecución del reembolso de tarjeta del lado del proveedor.

La matriz de promociones y valor de clientes ejercita reglas versionadas en borrador, activas, pausadas y archivadas; aislamiento de tenant/rol; segmentación por producto, categoría, sede, cliente, cantidad y ventana UTC; precedencia exclusiva y combinable; prioridad del precio manual; huellas obsoletas; clientes heredados; conversión FEFO por vencimiento aprobada por gerente; y comportamiento seguro de rechazo en farmacia. Recorridos independientes del servidor fijan precios de puntos enteros, rechazo por saldo insuficiente y competencia por último saldo, pagos mixtos de fidelización/crédito de tienda, finalización de borradores, devoluciones sucesivas, restauración única al anular y paridad de libro/saldo materializado. El recorrido real del navegador configura la función, activa una promoción dirigida, cobra puntos + crédito de tienda + tarjeta, comprueba evidencia congelada de SQLite, recarga historial EN/ES, devuelve el ticket con evidencia externa del proveedor y concilia ambos libros de valor del cliente hasta sus saldos iniciales.

La matriz de integración de farmacia ejercita políticas de Colombia y países no admitidos, clasificación OTC/con receta/controlado, autorización efectiva del empleado, autenticación de evidencia cifrada, referencias duplicadas y vencidas, consumo parcial determinista, selección acotada de evidencia fragmentada alineada con el contrato de venta de 200 ID, rechazo de reutilización concurrente, aislamiento de tenant/sede, FEFO por lote, vencimiento, cuarentena, incidentes de cadena de frío, retiros sobre procedencia de compra y transferencia, devoluciones exactas, destrucción, devolución a proveedor, cambios de fecha comercial, adopción de migraciones y búsqueda de 50,000 productos. La cobertura de componentes fija motivos de bloqueo del perfil, cambios de sujeto en el cobro, renovación de aprobación de evidencia externa y límites de PII para gerente/administrador.

El recorrido compartido de día de farmacia en `e2e/shared/pharmacy-*-journey.ts`, ejecutado por `e2e/web/pharmacy-operations.spec.ts` y su equivalente Electron, crea datos operativos desde la UI: selección explícita de Colombia y recarga, perfil de farmacia, unidad, proveedor, medicamentos, compras de lotes exactos, apertura de caja, autorización profesional, cliente, registro y aprobación de receta. Comprueba búsqueda por ingrediente, FEFO OTC, cuarentena por cadena de frío, cobro bloqueado sin identidad/evidencia, orden no válido de fechas de receta, dispensación aprobada una sola vez después de recargar y medicamentos controlados que siguen deshabilitados pese a las existencias y credenciales profesionales. Luego el operador inicia un retiro de producto, lee el recibo afectado desde la tabla de retiros y reembolsa la unidad vendida exacta. El lote retirado recibe esa unidad sin volverse vendible, incluso tras recargar en español. El oráculo web concilia saldos SQLite por tenant/sede, asignación de dispensación, evidencia consumida y almacenamiento sellado de credenciales; los mismos pasos de UI se ejecutan contra el servidor integrado y la base cifrada de Electron.
El día también recibe un lote realmente vencido y exige un rechazo tipado del comando real de venta, registra una receta vencida y rechaza su aprobación, y luego cambia a un país no admitido desde ajustes de empresa. La dispensación OTC consume un lote válido recibido por separado; los medicamentos con receta y controlados siguen bloqueados. Los comandos fallidos no modifican caja, cantidades de lotes ni evidencia consumida. Las respuestas HTTP negativas intencionales se aceptan solo tras verificar procedimiento exacto, estado y error comercial; un contrato de diagnóstico independiente rechaza errores ajenos o duplicados.

El recorrido complementario `pharmacy-transfers.spec.ts` crea una sede de destino, envía cantidades exactas activas y en cuarentena, las recibe después de cambiar de sede y verifica su estado tras recargar. Localiza el recibo original mediante su proveedor, devuelve una unidad exacta en cuarentena del origen y concilia ambas sedes, asignaciones congeladas de transferencia y cantidad/costo de devolución a proveedor en SQLite.
El recorrido independiente `pharmacy-roles.spec.ts` crea cuentas de gerente y cajero desde la UI y cambia de actor mediante cierre autoritativo de sesión. Comprueba en la respuesta real del gerente la identidad de cliente redactada, controles profesionales de solo lectura, textos de privacidad EN/ES y redirección de ruta de cajero sin lecturas privadas de farmacia. Los wrappers web y Electron conservan capturas y rechazan diagnósticos inesperados del cliente; el destino de escritorio usa el servidor integrado y la base cifrada.

El aprovisionamiento inicial de identidad/empresa/sede sigue siendo requisito previo de pruebas, no evidencia de creación inicial del tenant desde la UI. Las carreras de dispensación concurrente y retiro tienen cobertura de integración, no una simulación de farmacia real con múltiples terminales. Ni estos recorridos ni las pruebas unitarias sustituyen revisión legal, hardware físico, proveedores de registros ni un piloto de farmacia en producción.

`operator-journeys.json` es el índice ejecutable de once recorridos que definen un turno: primera venta, carrito suspendido, pago dividido, aprobación de gerente, reembolso, cierre ciego de caja, cierre diario firmado, recepción de compra, transferencia entre sedes, cambio seguro de operador y un día minorista completo. Cada entrada posee un archivo/título exacto de Playwright y declara cobertura de rol, idioma, viewport, interacción y continuidad. `scripts/check-operator-journeys.mjs`, invocado por `ci:web`, falla cuando desaparece una prueba indexada, su título cambia sin actualizar el contrato, se elimina un recorrido obligatorio o la matriz pierde una variante operativa requerida. El contrato indexa flujos reales; no reemplaza su ejecución en navegador.

El recorrido de día minorista demuestra conciliación entre módulos. Desde el navegador real realiza conteo ciego y aprobación, crea/envía/recibe un borrador de reposición, abre asistencia y caja, suspende entre recargas un carrito de dos unidades, lo cobra, devuelve una unidad después de un relevo de gerente, registra y liquida la factura del proveedor, transfiere una unidad a otra sede, cierra la caja y el día, vuelve a recargar y verifica existencias finales por sede y agregadas respaldadas por SQLite. Paquetes reales independientes mantienen el mismo núcleo minorista calificado para seguimiento de lotes alimentarios, procedencia serializada de compra/venta/devolución/transferencia y ventas de hijos de variantes Talla x Color. Esos paquetes no afirman pedidos automáticos ni conciliación externa de proveedores. El recorrido compartido independiente de conteo por identidad ejercita cantidades de lotes y escaneos de series tanto en web como en Electron.

El esquema v3 también selecciona evidencia real de UX agregada para creación de producto, primera venta, cierre firmado, recepción de existencias y recuperación operativa. Los recorridos referenciados de Playwright deben comprobar la ruta actual, un primer control utilizable concreto y el payload `observability.reportTaskMeasurement` emitido por el navegador, incluidos retrocesos esperados y errores de validación/recuperación. El helper E2E observa la solicitud tRPC real en vez de depender de la consulta de persistencia, por lo que la prueba sigue ejecutándose cuando un tenant optó por no almacenar métricas agregadas. Estas señales deterministas detectan montaje de rutas roto, primeras acciones inaccesibles, pérdida de comentarios de validación y bucles de recuperación; no afirman un estudio moderado de usabilidad ni cobertura real de NVDA en Windows.

El mismo contrato selecciona un recorrido ejecutable para cada área crítica del turno bajo `criticalE2E`: primera venta para vender, aprobación exacta del gerente para control, cierre diario firmado inmutable para cierre y transferencia entre sedes con diferencias para existencias. Esas cuatro pruebas llevan la etiqueta Playwright `@critical` y se ejecutan serialmente mediante `pnpm run test:e2e:web:critical`. El verificador mantiene el subconjunto en cuatro o menos, rechaza áreas faltantes o cambios de etiqueta e impide que un quinto recorrido etiquetado amplíe silenciosamente el presupuesto de CI. CI web en push y pull requests ejecuta este subconjunto acotado después de `ci:web`; la suite completa del navegador sigue siendo el requisito local para cualquier flujo afectado de inicio de sesión, ventas, inventario, importación o navegador.

El contrato opcional `test:e2e:web:soak` mantiene vivo un renderer autenticado en vez de recargar entre recorridos. Después de cinco ciclos de calentamiento ejercita creación/detalle de productos, historial de ventas, transiciones de rutas y sus ciclos de consultas durante 30 ciclos medidos. Cada punto de control fuerza GC de Chromium y registra heap JS usado y conteos de documentos, nodos DOM y listeners activos; solo se controla el crecimiento retenido final menos la línea base, porque un pico transitorio no es una fuga. La misma prueba en ejecución cierra el diálogo OCR de compras mientras la persistencia de carga se mantiene deliberadamente en curso y comprueba que se revoque su URL exacta de previsualización Blob antes de completar la respuesta tardía. La suite normal del navegador excluye `@long-shift-soak`; `ci:web` sigue ejecutando el comparador puro de crecimiento y el contrato de comando/presupuesto.

El contrato de recuperación operativa está definido en `packages/shared/src/operational-readiness.ts`. Cubre sincronización, entrega fiscal, hardware de recibos, pagos electrónicos, respaldo cifrado y actualizaciones de escritorio. `scripts/check-operational-readiness.mjs`, invocado por la validación web de CI, falla si un servicio pierde su propietario explícito, objetivo de respuesta, umbral, ancla de runbook, ruta de recuperación o título exacto de ejercicio ejecutable. El smoke de Operaciones verifica que el mismo contrato sea visible en inglés y español y que las acciones de recuperación lleguen a la superficie responsable. También inserta un incidente real de pago rechazado en outbox, lo reintenta como administrador, verifica el evento de auditoría y estado sin fallo y confirma en el navegador que baja el conteo invalidado de elementos que requieren atención. El mismo ejercicio demuestra que la medición agregada registra un éxito `recover_operation` con resultado exitoso de recuperación. Esto fija el ciclo señal → acción → mutación → resultado medido → cola renovada, más allá de la navegación.

### Evidencia de preparación vertical y Customer Display

`setupReadiness.vertical` tiene una suite dedicada de 14 pruebas del servidor que ejercita perfil sin definir, aislamiento de tenants, requisitos de lote/registro/política de farmacia y autorización activa de usuario en el mismo país, registros sanitarios vencidos, credenciales profesionales corruptas o con clave no disponible, rechazo seguro por política no admitida, unidades de venta inactivas, fechas comerciales locales del tenant, separación de recetas de ferretería/carnicería, módulos opcionales de restaurante y Customer Display, rechazo por rol y cambio de perfil que deja el catálogo intacto. La evidencia de recetas se agrega en SQL acotado al tenant, en lugar de materializarse en JavaScript. La suite de tarjeta UI cubre estados de carga/error, conteos fácticos, estado opcional frente a atención, renovación inmediata tras mutaciones de perfil/módulo/país, vínculos profundos seguros, español LATAM neutral y axe. Un recorrido real de perfil de farmacia lee evidencia persistida del tenant, muestra el aviso orientativo y sigue su vínculo de recuperación sin convertir la preparación en un bloqueo del cobro ni afirmar certificación.

Las suites unitarias y de componentes de Customer Display fijan la proyección v1 permitida, límites económicos y de tamaño, revisiones de enteros seguros y forma ISO de moneda, fallback seguro de canal/almacenamiento, emparejamiento y ciclo de vida acotado, controles de alcance y reloj, ocultamiento seguro sin conexión/por antigüedad, reconexión explícita, cambio de caja, renderizado EN/ES, limpieza al cerrar sesión y umbral de WCAG grave. El descubrimiento de cajas solo lee sobres locales que coinciden con un emparejamiento UUID imposible de adivinar; la pantalla no monta proveedores de autenticación, tenant ni tRPC y no existe un endpoint del servidor para ella. El recorrido web habilita el módulo desde la UI autenticada, abre y reutiliza la ventana real con nombre sin toast falso de error, refleja un carrito real solo en la caja emparejada, demuestra que no hay PII ni identificadores internos de producto/unidad en el contenido ni URL, no realiza solicitudes API, oculta todos los valores previos sin conexión y limpia la proyección pública al cerrar sesión.

El recorrido de Electron repite activación del módulo, creación de producto, apertura de sesión de caja, publicación de carrito y pantalla en vivo mediante el preload real y el servidor Fastify en el mismo proceso. Verifica que activar repetidamente enfoca y reutiliza un solo `BrowserWindow` de Customer Display, mientras los contratos unitarios demuestran que aperturas concurrentes comparten una operación en curso y un fallo de carga rechaza a todos los que esperan, destruye la ventana parcial e impide un éxito IPC falso. El recorrido demuestra que el renderer auxiliar no tiene `window.electron`, `window.session`, `window.api`, base de datos, sincronización, respaldo, sistema de archivos, actualizador, impresión, destino de runtime, Hub ni capacidad de dispositivo, y no hace solicitudes API. Su acción de cierre cierra solo esa ventana mientras la sesión POS principal sigue utilizable. El mismo recorrido real reabre la pantalla, cierra la ventana POS propietaria y demuestra que el renderer auxiliar se cierra en lugar de retener datos obsoletos o mantener Electron vivo.
Una regresión del handler sin Electron también demuestra que una sesión de escritorio ausente u obsoleta falla antes de validar el emparejamiento y de crear cualquier `BrowserWindow`; el enlace main/preload devuelve y desenvuelve únicamente el sobre acotado de sesión. Son contratos de software del navegador/ventanas; la distribución física en un segundo monitor, conexión en caliente, kiosco, escalado y privacidad siguen siendo evidencia ejecutada por operadores.

`apiBootstrap.test.ts` y las pruebas del reportero Web Vitals verifican inicialización HTTP segura con una sola operación en curso, propiedad del reintento tras fallo de conexión y conservación de valores del primer pintado y ruta mientras la inicialización está pendiente.
`e2e/web/telemetry-bootstrap.spec.ts` retiene la respuesta inicial de salud y demuestra que ningún POST la precede con cookies anónimas, obsoletas, válidas o con CSRF malformado. Después verifica restauración real de sesión o limpieza de cookie obsoleta y resultados individuales exitosos de telemetría. Un lote HTTP 207 inicial puede contener legítimamente telemetría exitosa y una renovación anónima 401; las aserciones inspeccionan cada operación en lugar de eximir toda la respuesta de validación.
`observability-csrf.test.ts` fija por separado el rechazo HTTP de CSRF ausente/no coincidente para telemetría con cookies. No se introduce exención de telemetría ni reintento general de 403, y sigue siendo obligatorio el contrato sin API de Customer Display.

La suite Electron inicia el runtime real de escritorio y valida sandbox del renderer, servidor integrado, arranque autenticado de la aplicación, creación de respaldo cifrado, escritura en bóveda de nube, programación y preparación para restauración. Diez recorridos del operador independientes del destino se ejecutan contra el bundle de desarrollo o una aplicación de escritorio empaquetada: primera venta, carrito suspendido, pago dividido, aprobación de gerente, cierre ciego de caja, cierre diario firmado, reembolso, recepción de compra, transferencia de inventario entre sedes y relevo seguro de personal. El recorrido de aprobación mantiene montado el cobro exacto del cajero mientras otro gerente elegible presenta un PIN nuevo, y demuestra consumo único de autorización y evidencia de auditoría correlacionada e inmutable de solicitud, aprobación y consumo. El recorrido de cierre firmado verifica la respuesta PDF almacenada y demuestra que firmante y hash de evidencia siguen inmutables tras recarga del renderer y autenticación nueva. El recorrido de reembolso demuestra compositor normalizado de devolución, autoridad directa del gerente, restauración visible de inventario y evidencia inmutable de auditoría de actor y motivo tras reautenticación. El recorrido de recepción de compra demuestra detalle de recepción completada, efectos exactos sobre existencias agregadas y por sede y evidencia inmutable de recepción atribuida a actor tras autenticación nueva. El de transferencia demuestra débito exacto del origen, custodia en tránsito, recepción con diferencias en destino, existencias resultantes agregadas y por sede y evidencia inmutable de crear/recibir atribuida a actor tras autenticación nueva. El de relevo demuestra que un administrador puede registrar un PIN de cajero y ceder el mismo terminal sin filtrar acceso a rutas privilegiadas, mientras el cajero seleccionado persiste tras recargar el renderer y la fila de auditoría actor/objetivo sigue disponible tras autenticación nueva.
Las pruebas Electron del lado de Node fijan además política de URL de Store Hub, sellado con llavero del SO, permisos solo del propietario para sobres de credenciales, rotación de renovación tras reiniciar la app, limpieza de sesiones rechazadas, registro IPC de token exacto y restricciones de encabezados/rutas del proxy API de destino fijo. También enumeran los 13 canales db/sync tras un núcleo sin Electron que exige primero sesión, demuestran que el setter de ID de dispositivo no persiste antes de iniciar sesión y fijan excepciones previas al login de idioma/lectura de dispositivo. El smoke real de Electron borra el estado de sesión del proceso principal bajo un renderer autenticado y exige UI localizada de reingreso sin error crudo de invoke ni diagnóstico esperado de error en main antes de volver al login. Las pruebas compartidas, web, servidor y Electron también fijan enmarcado SSE incremental, fetch con Authorization, renovación y reintento de Store Hub, reconexión acotada con `Last-Event-ID`, limpieza de streams y revocación de `sessionVersion`. La suite web E2E abre el stream KDS real, verifica su encabezado Bearer, revoca esa sesión y observa la redirección canónica al login tras revalidar el servidor. Su observador usa un contenedor independiente de cookies API para que el segundo principal no herede la cookie de renovación del operador del navegador y cruce accidentalmente el límite CSRF previsto.

El recorrido Companion usa un tenant aislado con el módulo habilitado y dos principales: un gerente firma el cierre actual mientras un visor ya conectado recibe una invalidación sin payload y recarga metadatos verificados. El mismo recorrido fija interfaz móvil EN/ES, ocultamiento explícito sin conexión, renovación obligatoria de red al reconectar, limpieza de caché al cerrar sesión y una captura móvil. Las pruebas de compilación inspeccionan el service worker generado y rechazan caché de API o falta de recursos del shell.

El recorrido de importación inicial también fija la semántica de artículos de servicio de extremo a extremo: la vista previa expone la columna de seguimiento de existencias y rechaza existencias iniciales para un servicio, la fila aceptada persiste como servicio, los selectores de inventario y compras lo omiten y la búsqueda normal de ventas sigue ofreciéndolo. Las pruebas del servidor fijan el invariante correspondiente de escritura al rechazar un servicio antes de crear la cabecera de compra o pedido de inventario.

Las regresiones de niveles de precio se distribuyen entre suites compartida, servidor y web. Las compartidas definen fallback de unidad base/alternativa; las del servidor, resolución segura de cliente por tenant, instantáneas congeladas de tres precios de venta, finalización de borradores, persistencia de cotizaciones y migración/completado heredado; las web demuestran que seleccionar un cliente no cambia precios silenciosamente y una acción explícita actualiza borradores de Ventas, POS Touch y cotización. Cualquier cambio en estos flujos visibles sigue exigiendo el smoke con el destino en ejecución descrito arriba, incluida la lectura posterior de una cotización persistida o venta completada.

Las pruebas de cobro de cotizaciones también atacan bypasses del renderer: escrituras directas de Zustand, productos de creación rápida, adiciones por código de barras/omnibox global, deshacer y cambios de nivel no pueden alterar términos comerciales bloqueados. La selección de series sigue siendo la única mutación limitada de cotización, y un cliente creado rápidamente se vincula solo al workspace editable que lo solicitó, no al ticket que abra después el panel de pago.

Las regresiones de impuestos normalizados de línea fijan el límite de uno a cuatro componentes. Las pruebas del servidor cubren tasas activas del tenant, unicidad y techo de posición en la base, actualizaciones de producto no relacionadas, redondeo inclusivo/exclusivo de IVA + INC de Colombia, instantáneas de venta/cotización/fiscal, completado de migración heredada, exportación de privacidad por tenant, paridad de cabecera, ampliación de recibo y el borrador UBL colombiano honestamente sin firmar. Las pruebas MX/CL exigen rechazo seguro para una combinación que sus serializadores no pueden conservar. Las pruebas web cubren estado del formulario de componentes y salida IVA/INC del recibo del navegador desde una línea. Los cambios visibles del producto siguen exigiendo un smoke en ejecución que guarde y recargue ambos componentes, complete la venta y verifique evidencia separada del recibo. Estas pruebas no afirman transmisión a proveedor, certificación ni conformidad de la autoridad.

Las validaciones de CI de servidor y escritorio también consumen `perf-budget.json::operationalProfile`: el servidor mide una vista previa/commit de importación inicial de productos de tamaño máximo; las pruebas de escritorio cronometran un recorrido de respaldo cifrado de 5,000 filas y exigen una cola acotada de recuperación; la validación del runtime Electron comprueba tiempo de arranque junto con memoria de main/renderer. Consulta `PERF-BUDGETS.md` para umbrales y el límite de artefactos empaquetados.

CI del servidor además ejecuta el contrato aislado de escala de búsqueda después de cobertura y perfil de tienda. Amplía un tenant a 1,000, 10,000 y 50,000 productos con perfil de farmacia en cada fila, y fija relevancia, aislamiento de tenant, cardinalidad FTS/perfil, planes de consulta indexados y p95 para SKU y registro sanitario exactos, FTS minorista/farmacia selectivo y amplio y búsquedas de subcadena de compatibilidad. También perfila el conjunto híbrido semántico acotado de 200 ID candidatos sin contactar un proveedor de IA. En el mismo catálogo, el procedimiento de enrutamiento de cocina del gerente cubre búsquedas literales SKU/nombre, primeras/profundas páginas keyset y reglas dispersas solo configuradas, comprobando ID, cursores y proyecciones de reglas exactos. Las lecturas de cocina deben cumplir los techos p95 existentes de búsqueda de subcadena; el perfil no introduce un presupuesto más flexible para la consulta con join. El tiempo de construcción de perfiles de farmacia tiene presupuestos propios para 1,000/10,000/50,000 filas, reutiliza los techos existentes de construcción de catálogo y la tolerancia del host sin cambios del 35%, sin ocultar la nueva fase de escritura dentro del timeout absoluto. El perfil está separado deliberadamente del pool paralelo de cobertura; consulta `PERF-BUDGETS.md` para muestras y líneas base.

La consulta de código exacto además tiene regresiones con SQLite real para reutilización de sentencias entre tenants y valores de filtro, filtros falsos frente a ausentes, prioridad de cuatro carriles y deduplicación antes del límite final, propiedad del perfil de farmacia, enlace literal de entradas, mutaciones/rollback en vivo y conexiones independientes o recreadas. Solo se reutilizan sentencias preparadas, con un máximo de 32 formas de filtro por DB; nunca se almacenan en caché resultados de consultas ni valores vinculados al tenant.

La selección de vectores de productos también tiene evidencia retenida de CI sin red. Las pruebas de corpus y evaluador fijan 36 productos representativos, 24 consultas graduadas en español LATAM neutral y entre idiomas, validación segura de mapas de vectores y cálculo de métricas de recuperación. Las pruebas de códec/almacenamiento fijan el sobre versionado little-endian `PVEC`, compatibilidad JSON heredada, rechazo de payload corrupto, recall/error float32 y límite de producción de 200 candidatos. La prueba de vinculación de evidencia rechaza cambios entre SHA del corpus, predeterminado Ollama seleccionado, informes retenidos y contrato del códec. Volver a ejecutar proveedores sigue siendo un benchmark explícito del operador porque CI no debe necesitar Ollama ni credenciales de nube. Consulta `PERF-BUDGETS.md` y [ADR-0011](architecture/0011-product-search-vectors.md).

## Mapa de evidencia de robustecimiento

La línea base actual de robustecimiento del producto está representada por contratos durables y ejecutables:

| Límite de calidad                                        | Evidencia canónica                                                                                                                                                                                                                                                                                                                 | Validación                                                                              |
| -------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------- |
| Adopción de Operator Deck                                | `scripts/check-operator-deck-adoption.mjs` y sus pruebas de regresión                                                                                                                                                                                                                                                              | `ci:web`                                                                                |
| Recorridos que definen el turno del operador             | `operator-journeys.json`, sus cuatro flujos críticos etiquetados, once recorridos indexados de navegador y diez adaptaciones Electron independientes del destino                                                                                                                                                                   | `ci:web`, `test:e2e:web:critical`, `test:e2e:web` y `test:e2e:electron`                 |
| Accesibilidad y diseños adaptables                       | `e2e/web/a11y.spec.ts`, `assistive-technology.spec.ts`, `navigation-responsive.spec.ts` y `payment-drawer-responsive.spec.ts`                                                                                                                                                                                                      | `test:e2e:web`                                                                          |
| Contraste de tokens de temas claro/oscuro                | `scripts/check-contrast.mjs` mide los mapas de tokens claros (`:root`) y oscuros (`:root` + `.dark`, orden del código) en cascada tras resolver alias `var()`; las pruebas rechazan ámbitos/pares faltantes, colores no admitidos o translúcidos, conversiones no finitas, semántica CSS clamp y regresiones solo claras u oscuras | validación estática `ci:web`; no sustituye comprobaciones de accesibilidad renderizada  |
| Comportamiento de datos densos                           | `e2e/web/design-system-scale.spec.ts`, incluido el contrato de tabla acotada de 1,000 filas                                                                                                                                                                                                                                        | `test:e2e:web`                                                                          |
| Memoria retenida en el mismo renderer                    | `e2e/web/long-shift-soak.spec.ts`, su comparador puro de crecimiento y `perf-budget.json::longShiftSoak`                                                                                                                                                                                                                           | contratos de `ci:web` más `test:e2e:web:soak` opcional                                  |
| Integridad del journal de migraciones                    | `migrations-parity.test.ts`, `migration-tracking.test.ts`, `scripts/ensure-migrations-bundled.mjs` y las guardas del snapshot                                                                                                                                                                                                      | `ci:server` más `ci:desktop`                                                            |
| Planes de consulta y escala de tienda/búsqueda/auditoría | `perf-store-profile.test.ts`, `perf-product-search-profile.test.ts`, `perf-audit-chain-profile.test.ts`, `perf-trpc-latency.test.ts` y `perf-budget.json`                                                                                                                                                                          | `ci:server`                                                                             |
| Promociones y pasivos de valor de clientes               | `promotions.test.ts`, `customer-value-tenders.test.ts` y `e2e/web/retail-promotions-loyalty.spec.ts`                                                                                                                                                                                                                               | `ci:server`, `ci:web` y `test:e2e:web`                                                  |
| Perfiles verticales y semántica GS1 por sede             | pruebas compartidas de perfil/plantilla/GS1, seguridad de módulos/catálogo, ventas/compras en milésimos, autoridad del código de barras y evidencia real de UI                                                                                                                                                                     | `ci:shared`, `ci:server`, `ci:web` y `test:e2e:web`                                     |
| Compras de lotes exactos y transformaciones              | suites del servidor de compra/devolución/transferencia por lote exacto y transformación, regresiones de payload/detalle UI, migración `0056` y ADR-0018                                                                                                                                                                            | `ci:server`, `ci:web`, `ci:desktop`, más smoke web/Electron en ejecución                |
| Selección de vectores/modelos de producto                | `product-embedding-evidence.test.ts`, `vector-codec.test.ts`, corpus/informes retenidos y ADR-0011                                                                                                                                                                                                                                 | `ci:server` más benchmarks del operador                                                 |
| Continuidad y recuperación de escritorio                 | `recovery-rehearsal.test.ts`, ensayo cifrado de recuperación y validación de memoria/arranque del runtime Electron                                                                                                                                                                                                                 | `ci:desktop` más `rehearse:upgrade-recovery`                                            |
| Recuperación cifrada empaquetada                         | `packaged-recovery-rehearsal.test.ts`, `run-packaged-recovery-rehearsal.mjs` y validación de evidencia del candidato                                                                                                                                                                                                               | `ci:desktop`, `ci:release`, más la matriz manual completa de escritorio                 |
| Responsabilidad de recuperación y acciones ejecutables   | `packages/shared/src/operational-readiness.ts`, `scripts/check-operational-readiness.mjs` y `e2e/web/operational-readiness.spec.ts`                                                                                                                                                                                                | `ci:web` más `test:e2e:web`                                                             |
| Continuidad autenticada en tiempo real                   | pruebas del parser SSE compartido, pruebas SSE del servidor, pruebas Electron de Store Hub y `e2e/web/realtime-auth.spec.ts`                                                                                                                                                                                                       | CI de workspaces más `test:e2e:web`                                                     |
| PWA Companion con privilegio mínimo                      | `companion-snapshot.test.ts`, contratos del worker generado y `e2e/web/companion.spec.ts`                                                                                                                                                                                                                                          | `ci:server`, `ci:web` y `test:e2e:web`                                                  |
| Preparación vertical de autoservicio                     | `vertical-readiness.test.ts`, `VerticalReadinessCard.test.tsx` y `e2e/web/vertical-readiness.spec.ts`                                                                                                                                                                                                                              | `ci:server`, `ci:web` y `test:e2e:web`                                                  |
| Privilegio mínimo de Customer Display                    | pruebas de proyección/feed/shell, contratos de preload/ventana, `e2e/web/customer-display.spec.ts` y `e2e/electron/customer-display.spec.ts`                                                                                                                                                                                       | `ci:web`, `ci:desktop`, `test:e2e:web` y `test:e2e:electron`                            |
| Conversión de cotizaciones y cuentas de proveedores      | pruebas atómicas de router, `e2e/web/quotations.spec.ts`, `e2e/web/provider-payables.spec.ts` y contrato de limpieza de línea base empezando por hijos                                                                                                                                                                             | `ci:server`, `ci:web`, `ci:shared` y `test:e2e:web`                                     |
| Atajos exactos y regresiones de tareas en ejecución      | pruebas canónicas de atajos/roles, contratos de medición de tareas de esquema v3 y `e2e/web/shortcuts.spec.ts`                                                                                                                                                                                                                     | `ci:web` y `test:e2e:web`                                                               |
| Avisos del grafo completo de dependencias                | `scripts/run-dependency-audit.mjs` más auditoría de registro de pnpm de severidad baja y consulta de avisos del pnpm fijado en `packageManager`                                                                                                                                                                                    | cada validación CI de workspace; todo aviso sigue provocando fallo seguro               |
| Ciclo de vida exacto de overrides de dependencias        | `config/exact-overrides-policy.json` y `scripts/check-exact-override-policy.mjs`                                                                                                                                                                                                                                                   | `ci:shared` rechaza metadatos de revisión faltantes, obsoletos, duplicados o vencidos   |
| Alcanzabilidad de dependencias en runtime                | grafos de producción con raíces web, servidor y escritorio más `config/runtime-dependency-reachability.json`                                                                                                                                                                                                                       | la salida de auditoría clasifica versiones instaladas vulnerables por ruta de artefacto |

Este mapa demuestra que la línea base de desarrollo local y validación automatizada sigue cubierta. No sustituye la evidencia multiplataforma de empaquetado, firma, certificación de proveedores, dispositivos físicos ni pilotos controlados requerida para preparación de lanzamiento.

Los overrides exactos de registro se revisan como excepciones explícitas y temporales, no como decoración permanente del lockfile. La política vincula selector y destino, exige responsable, justificación, criterios de eliminación y plazo por categoría, y falla de forma segura tras 14 días para techos de regresión, 30 días para mínimos de seguridad o deprecación y 90 días para fijaciones de compatibilidad. Una revisión elimina un override innecesario o renueva su evidencia y plazo solo después de que aprueben `pnpm run ci:audit` y la validación de runtime correspondiente. Los reemplazos locales `file:` son paquetes mantenidos del workspace y no deuda de fijación de versiones.

El alcance de auditoría se deriva de rutas, nunca del nombre de paquete ni de su alcance de desarrollo declarado. El wrapper obtiene el informe completo de avisos de pnpm y construye grafos de producción desde las raíces del bundle web, servidor independiente y Electron empaquetado. Los hallazgos se cotejan con la versión instalada vulnerable antes de rotularlos como alcanzables en runtime, no alcanzables en runtime o desconocidos. El contrato Electron fija explícitamente la ruta distribuida `@puntovivo/desktop → electron-updater → js-yaml` y rechaza Electron Forge en el grafo de producción de escritorio. Todo aviso de severidad baja o superior hace fallar CI, incluidos los de herramientas, y cualquier ambigüedad de registro, JSON, grafo o versión provoca fallo seguro.

La etiqueta no alcanzable en runtime por sí sola tampoco permite ignorar un aviso: es un resultado conservador del grafo de manifiestos. Ahora es la condición previa para la única excepción legítima, una disposición con vencimiento registrada en `config/audit-dispositions.json` y descrita en [SECURITY.md](SECURITY.md). La auditoría rechaza una disposición cuyo aviso clasifica como alcanzable en runtime o desconocido, cuyo paquete no coincide o cuya fecha de revisión venció, y falla si una disposición sobrevive al aviso que cubre. El argumento de bundle/importación y artefacto empaquetado sigue siendo una afirmación humana registrada y acotada por el plazo de revisión, no una demostración automatizada, porque la auditoría se ejecuta antes de que exista una compilación para inspeccionar.

## Requisitos adicionales del candidato a versión

Las validaciones automatizadas son necesarias pero insuficientes para una versión de escritorio. Un candidato también necesita:

- validación manual de paquetes en Linux, macOS y Windows;
- verificación de firma y notarización donde haya credenciales;
- instalación limpia y actualización desde la versión anterior de producción;
- comprobaciones de migración de base y rechazo de versión anterior;
- ensayo de respaldo y restauración con volumen de datos equivalente a producción;
- comprobaciones de impresora, cajón, escáner y terminal para cada dispositivo admitido;
- revisión de limitaciones conocidas en `PROJECT-STATUS.md` y notas de versión.

El workflow manual **Build Desktop** solo acepta un SHA completo de commit de candidato de 40 caracteres. Cada plataforma seleccionada obtiene ese commit exacto. Una compilación completa limpia la salida de paquetes, crea el instalador de la plataforma, ejecuta el smoke completo del runtime empaquetado (incluida la estructura de módulos nativos), ejecuta un recorrido de primer inicio de sesión del renderer empaquetado, realiza la recuperación cifrada dentro del binario Electron empaquetado y carga:

- el instalador exacto `Puntovivo-<version>-<os>-<arch>`;
- su blockmap cuando electron-builder emite uno;
- el feed de actualización `latest*.yml` correspondiente;
- `packaged-recovery-<os>[-<mac-generation>]-<short-sha>.json`;
- `candidate-evidence-<os>[-<mac-generation>]-<short-sha>.json`.

El manifiesto vincula el SHA del candidato con versión exacta del paquete, plataforma, arquitectura, versión real del SO host, destino de soporte estable, nombres de artefactos, tamaños en bytes, checksums SHA-256 y referencia coincidente al feed de actualización. La evidencia macOS usa nombres distintos para Sequoia y Tahoe para no presentar un resultado de Tahoe como compatibilidad con Sequoia. También recalcula SHA-512 y tamaño del instalador y exige que coincidan con los valores que verificará electron-updater. La recolección falla si el checkout difiere del SHA solicitado, falta el instalador/feed esperado, el feed apunta a otra versión, sus metadatos de integridad difieren del instalador o no aprobó el smoke de estructura, runtime o renderer empaquetados. También falla salvo que el informe de recuperación empaquetada pertenezca al mismo SHA, versión, plataforma y arquitectura y apruebe cada comprobación descrita abajo. El recorrido del renderer es obligatorio en Linux, macOS y Windows. Demuestra origen personalizado seguro del renderer, puentes preload, acceso API integrado, autenticación de primer uso y pantalla inicial poslogin respaldada por datos. Usa una clave SQLCipher aleatoria por ejecución y un almacén temporal de credenciales Chromium para que la automatización UI no dependa de prompts del llavero del runner; el smoke separado de runtime sigue ejercitando el arranque normal con almacén de claves del SO. Este contrato de nombres exactos impide presentar salida local obsoleta como evidencia actual.

La confianza de distribución ahora se mide. En macOS el recolector ejecuta las herramientas del propio host contra el bundle empaquetado — `codesign --verify --deep --strict`, `xcrun stapler validate` y `spctl --assess` — y registra uno de cuatro veredictos junto con evidencia por comprobación:

- `trusted` — firmado, notarizado y aceptado por Gatekeeper.
- `signed-not-notarized` — firma válida sin ticket adjunto. Esto es lo que produce el workflow manual, porque firma ad hoc para que el smoke de runtime pueda iniciar la app y nunca carga credenciales de firma de versiones.
- `untrusted` — no se verificó la firma o la herramienta no pudo responder. Una herramienta ausente se registra como desconocida y nunca cuenta como aprobación.
- `unsupported-platform` — Linux y Windows, cuyos modelos de confianza no evalúa este recolector. Se informa como estado propio para no confundirlo con aprobación ni fallo; verifica esos hosts por separado con el verificador de firmas de Windows antes de aceptar un candidato.

El veredicto se informa, no se impone: una compilación manual no confiable es el resultado esperado y no debe hacer fallar la recolección. Solo `trusted` en cada plataforma requerida supera el control de versión, y alcanzarlo requiere el workflow de versiones con material Developer ID real; la firma ad hoc sigue siendo solo validación.

Ejecuta `pnpm run rehearse:upgrade-recovery` para el requisito de migración de base. Construye un fixture cifrado verificado v1.7.0 con dos grafos de tenant, lo actualiza a través del journal vigente, verifica un segundo arranque idempotente e inicia el contrato de compilación histórica en un proceso aislado para demostrar que se rechaza una versión anterior sin modificar la base. Luego agrega centinelas de esquema actual de asistencia, aprobación, privacidad, personal e inventario serializado; crea un ZIP cifrado en formato de producción; lo extrae en otro directorio de instalación; cambia la clave de la base preparada a una clave nueva de instalación; y arranca la base restaurada mediante el servidor real.

El informe demuestra huellas históricas y de dominios actuales, separación de tenants, conservación de identidad de dispositivo, separación de claves en ambos sentidos, inmutabilidad de la base de origen, tamaño/hash del bundle, hora de instantánea y tiempos de respaldo/restauración. El comando escribe el informe sanitizado en el directorio ignorado `.artifacts/recovery-rehearsal/`; consérvalo con la evidencia del candidato. El informe nunca debe contener claves SQLCipher, credenciales, identificadores de dispositivo, rutas absolutas ni filas comerciales sin procesar.

### Evidencia de recuperación cifrada empaquetada

El workflow manual completo **Build Desktop** ejecuta el modo de solo recuperación del ejecutable real empaquetado en cada sistema operativo seleccionado. No ejecuta el ensayo Node desde el código ni abre la base del operador. El wrapper del host crea almacenamiento temporal aislado, inicia el paquete con una bandera explícita de autorización de recuperación, valida el informe resultante, copia solo ese informe sanitizado a `out-builder` y elimina la instalación temporal.

El perfil inmutable `retail-annual-medium-v1` representa un año de una sede minorista activa: 2,500 productos, 10,000 clientes, 365 sesiones de caja cerradas, 50,000 ventas completadas, 150,000 líneas de venta y 50,000 filas de pago. El paquete debe:

1. crear el esquema actual desde sus migraciones empaquetadas y sembrar el perfil completo en una base SQLCipher;
2. crear y comprobar la integridad del formato ZIP de respaldo de producción;
3. rechazar una clave de cifrado ajena sin modificar la instantánea válida;
4. rechazar un ZIP cuya entrada de base cifrada se haya truncado;
5. restaurar y cambiar la clave en una instalación independiente, luego arrancar esa copia mediante el grafo del servidor empaquetado;
6. calcular huellas de cada fila comercial representativa antes y después de restaurar;
7. demostrar que el hash de bytes de la base original no cambió tras recuperar;
8. registrar versión de app, versión de esquema, plataforma, arquitectura, tiempo de recuperación y edad de la instantánea sin rutas, claves, credenciales, identidades de dispositivo ni filas comerciales.

Para un paquete ya compilado en el host actual, ejecuta:

```bash
pnpm run rehearse:packaged-recovery -- \
  --against-packaged apps/desktop/out-builder \
  --candidate-sha "$(git rev-parse HEAD)" \
  --output .artifacts/packaged-recovery/current-platform.json
```

Una aprobación local demuestra solo ese paquete y host. La preparación multiplataforma sigue exigiendo una ejecución completa y nueva del workflow para Linux, macOS y Windows contra el mismo SHA de 40 caracteres. No copies informes entre plataformas ni conviertas un ensayo desde el código en evidencia empaquetada.

## Gate 5 en máquinas representativas

Gate 5 queda deliberadamente fuera de CI alojado en GitHub. Cada plataforma distribuida y destino de soporte necesita su propio manifiesto; un candidato aprueba ese destino solo cuando una máquina representativa conserva evidencia vinculada por hashes de todas estas observaciones contra el mismo UUID de sesión, plataforma, arquitectura, versión observada del SO, versión de app y SHA completo del candidato:

1. instala el candidato firmado en un perfil de SO nuevo y aislado sin datos previos de usuario de Puntovivo, inícialo y captura la versión observada;
2. instala la versión firmada anterior admitida en otro perfil aislado, crea un canario determinista, recibe el candidato mediante la ruta de producción `electron-updater`, reinicia, observa versión del candidato e historial de actualización y exporta el mismo canario antes y después;
3. intenta el instalador firmado anterior admitido y conserva su rechazo visible más instantáneas cifradas de la base cerrada/con checkpoint idénticas byte por byte antes y después del intento. Las pruebas deterministas del actualizador cubren la política regresiva normal/rollback del appcast; la recuperación manual por instalación de emergencia sigue siendo un ejercicio separado del operador;
4. ejecuta todos los recorridos Electron desde una terminal interactiva independiente contra un checkout completamente limpio de ese candidato exacto; y
5. haz que alguien con rol de operador de versiones revise de forma independiente capturas distintas de instalación limpia, actualización y rechazo de versión anterior.

No realices ninguno de estos pasos contra el perfil de producción de un operador. Usa una cuenta del SO o imagen de máquina desechable y cierra Puntovivo antes de copiar la base cifrada. Conserva capturas y bases sin procesar localmente bajo el árbol ignorado `.artifacts/`; el manifiesto sanitizado contiene únicamente nombres de archivo, conteos de bytes, hashes, etiquetas acotadas de host, observaciones y una etiqueta no personal de rol de revisor.

El comando externo de Electron rechaza shells no interactivos y cualquier señal de CI, Codex, XCTest, inyección de bibliotecas dinámicas o worktree sucio. Es un límite de evidencia, no una solución alternativa para pruebas fallidas:

Genera un ID nuevo de correlación con `node -p "crypto.randomUUID()"` y usa ese UUID exacto tanto en el comando externo como en el borrador de Gate 5:

```bash
pnpm run test:e2e:electron:external -- \
  --candidate-root /absolute/path/to/clean-candidate-worktree \
  --packaged-app /absolute/path/to/clean-candidate-worktree/apps/desktop/out-builder-e2e/mac-arm64 \
  --session-id 018f6f8c-4e5b-7a21-8abc-1234567890ab \
  --output .artifacts/gate5/macos-sequoia/external-electron.json
```

`--candidate-root` permite que las herramientas actuales orquesten un checkout de versión histórica sin modificarlo; `--packaged-app` hace que Playwright maneje la build de prueba E2E empaquetada (`out-builder-e2e`, compilada en el worktree candidato con `package:desktop:e2e`) mediante la ruta CDP empaquetada en lugar de iniciar el bundle Electron de desarrollo. Como las builds de producción (`out-builder`) se compilan con `__PUNTOVIVO_E2E_BUILD__=false` y eliminan en compilación todos los hooks `e2e:*` y el bypass `PUNTOVIVO_DB_KEY`, Gate 5 empareja la suite sobre el sabor `e2e` con el smoke empaquetado sin hooks (`scripts/run-desktop-smoke.mjs` con y sin `--renderer`) sobre el candidato firmado real en `out-builder`. En el host representativo, coloca ambos instaladores firmados, las tres capturas distintas, exportaciones de canario antes/después, instantáneas cifradas de base antes/después y `external-electron.json` en un directorio de sesión. Crea `draft.json` allí con los campos finales del informe más un objeto `artifactFiles` cuyos diez valores sean nombres de archivo:

```json
{
  "schemaVersion": 1,
  "outcome": "passed",
  "sessionId": "018f6f8c-4e5b-7a21-8abc-1234567890ab",
  "candidateSha": "0123456789abcdef0123456789abcdef01234567",
  "candidateVersion": "1.11.0",
  "previousVersion": "1.10.0",
  "startedAt": "2026-08-28T09:00:00.000Z",
  "completedAt": "2026-08-28T11:00:00.000Z",
  "environment": {
    "platform": "darwin",
    "architecture": "arm64",
    "osVersion": "15.7.1",
    "supportTarget": "macos-15-sequoia-arm64",
    "machineProfile": "retail-register-apple-silicon"
  },
  "probes": {
    "cleanInstall": {
      "freshUserData": true,
      "installedVersion": "1.11.0",
      "firstLaunchSucceeded": true
    },
    "upgrade": {
      "fromVersion": "1.10.0",
      "offeredVersion": "1.11.0",
      "installedVersion": "1.11.0",
      "transport": "production-auto-updater",
      "updateHistoryRecorded": true
    },
    "downgrade": {
      "attemptedVersion": "1.10.0",
      "attemptMethod": "previous-signed-installer",
      "policyMode": "normal",
      "downgradeRefused": true,
      "refusalKind": "installer-refused"
    }
  },
  "artifactFiles": {
    "candidateInstaller": "Puntovivo-1.11.0-mac-arm64.zip",
    "previousInstaller": "Puntovivo-1.10.0-mac-arm64.zip",
    "cleanInstallCapture": "clean-install.png",
    "upgradeCapture": "upgrade.png",
    "upgradeCanaryBefore": "upgrade-canary-before.json",
    "upgradeCanaryAfter": "upgrade-canary-after.json",
    "downgradeCapture": "downgrade-refusal.txt",
    "downgradeDatabaseBefore": "downgrade-before.db",
    "downgradeDatabaseAfter": "downgrade-after.db",
    "externalElectronE2e": "external-electron.json"
  },
  "review": {
    "outcome": "approved",
    "reviewerRole": "release-operator",
    "reviewedAt": "2026-08-28T11:05:00.000Z",
    "notes": "Captures and immutable before/after pairs reviewed on the representative host."
  },
  "failureCode": null
}
```

Recolecta hashes de archivos reales, luego vuelve a leer cada archivo de forma independiente y exige un manifiesto revisado aprobado. El validador también analiza el informe externo de Electron y lo fija al mismo UUID de sesión, SHA, versión, SO exacto, plataforma, arquitectura y ventana de evidencia del control:

```bash
pnpm run collect:gate5-evidence -- \
  --input .artifacts/gate5/macos-sequoia/draft.json \
  --output .artifacts/gate5/macos-sequoia/gate5-manifest.json

pnpm run validate:gate5-evidence -- \
  --evidence .artifacts/gate5/macos-sequoia/gate5-manifest.json \
  --artifacts-dir .artifacts/gate5/macos-sequoia \
  --candidate-sha 0123456789abcdef0123456789abcdef01234567 \
  --candidate-version 1.11.0 \
  --previous-version 1.10.0 \
  --support-target macos-15-sequoia-arm64
```

La migración desde el código, las pruebas unitarias del mínimo sellado y los E2E deterministas del actualizador **no** demuestran que un par de versiones firmadas se actualice ni que una máquina representativa rechace el instalador firmado anterior. Gate 5 requiere ese recorrido observado del actualizador y el rechazo visible con los bytes de la base sin cambios.

Si falla cualquier comprobación de recuperación, el wrapper del host copia el informe acotado de fallo antes de devolver un código distinto de cero y el paso de artefactos lo carga de todos modos junto con los logs del workflow. La promoción sigue bloqueada. El paquete nunca sustituye la base de origen, por lo que el rollback inmediato consiste en seguir distribuyendo la última versión confiable y conservar la base cifrada original más su último respaldo válido conocido. El operador debe clasificar el `failureCode` estable, reproducir contra una copia aislada en el SO que falló y escalar fallos de integridad de base, clave incorrecta o mutación del origen antes de construir otro candidato. No se puede promover un candidato fallido repitiendo solo las plataformas exitosas.

## Soak de escritorio

`scripts/desktop-soak.mjs` corre la app construida contra una copia cifrada y
desechable de la base de demostración y la mantiene ocupada: ventas en
efectivo de un ítem por HTTP en loopback, caídas del worker del servidor
inyectadas por el directorio de control del soak y respaldos programados por
el worker. Cada venta que pierde su respuesta se reintenta con el mismo sobre
de comando hasta que el servidor contesta. Main imprime una muestra cada 15 s
con el working set de cada proceso, el heap y el RSS del worker, el peor
bloqueo del hilo principal y si había un respaldo en curso.

| Parámetro | Corto (`--profile=short`)               | Largo (`--profile=long`)                 |
| --------- | --------------------------------------- | ---------------------------------------- |
| Duración  | 20 min                                  | 8 h                                      |
| Ventas    | una cada 5 s                            | una cada 20 s, ráfagas de 10 cada 30 min |
| Respaldos | cada 5 min                              | cada 30 min                              |
| Caídas    | 2                                       | una por hora                             |
| Dónde     | `build-desktop.yml` con `soak`, Windows | la caja objetivo, a mano                 |

La corrida pasa solo cuando:

- cada venta que el cliente vio confirmada está en la base exactamente una
  vez, y no apareció ninguna otra;
- los números de venta y los consecutivos fiscales nunca se repiten, y cada
  venta de un tenant con emisión fiscal activa tiene su intent o su documento;
- la cadena de auditoría verifica al final;
- los reinicios en `worker-crashes.ndjson` igualan las caídas inyectadas y
  cada recuperación, medida hasta la primera respuesta sana, toma menos de
  10 s;
- cada respaldo termina bien y el peor bloqueo del hilo principal mientras
  corre uno queda dentro de
  `perf-budget.json::electronMainThread.maxStallMs`;
- en corridas de 2 h o más, la pendiente del working set de cada tipo de
  proceso en las últimas 6 h queda por debajo de 5 MB/h.

La emisión fiscal corre con el adaptador mock, que en un soak contesta tras
250 ms y falla una llamada de cada cinco con un error recuperable del
proveedor.

### Corrida corta

```bash
pnpm --filter @puntovivo/server run build
pnpm --filter @puntovivo/web run build
pnpm --filter @puntovivo/desktop run build:main:e2e
pnpm --filter @puntovivo/desktop run electron:ensure:binary
pnpm run soak:desktop --profile=short --out=output/soak
```

En CI, dispara `build-desktop.yml` con `soak` marcado; corre el perfil corto
en `windows-latest` y conserva `summary.json` y `samples.ndjson` como
artefacto.

### Corrida larga en la caja objetivo

Córrela en el Celeron J1900 con 4 GB antes de abrir una tienda y antes de cada
release. Usa una cuenta de Windows desechable, nunca el perfil de la tienda.

1. Instala Node desde `.nvmrc` con fnm, clona el commit candidato y corre
   `pnpm install --frozen-lockfile`.
2. Construye igual que para la corrida corta.
3. Cierra los demás programas, conecta el equipo a la corriente y desactiva la
   suspensión.
4. Corre
   `pnpm run soak:desktop --profile=long --out=C:\pv-soak\<date>`.
5. Guarda la carpeta de salida fuera del repositorio. Anota la tabla de
   veredictos, el p50/p95 de venta y las pendientes en las notas de release de
   ese candidato.

Usa el pico medido del heap del worker para fijar el tope de la generación
vieja (al menos el doble del pico) y la alerta de RSS, y luego registra ambos
en el ADR 0034.

## Contratos de regresión de reservas, entregas e inbox firmado

Las suites de cumplimiento distinguen intención operativa de autoridad financiera:

- `reservations.test.ts` y las suites de ventas de restaurante cubren capacidad de mesas, solapamientos, vínculo explícito de versión/grupo de reserva, entradas heredadas y reverificaciones de elegibilidad bajo el bloqueo de escritura.
- `deliveryOrders.test.ts` cubre transiciones estrictas, validación de repartidor/motivo, propiedad de venta, rechazo de venta reembolsada, repetición y rollback transaccional.
- `external-orders.test.ts` cubre ingreso firmado, identidad nonce/evento, cancelación reordenada, aceptación del catálogo local y reversión financiera explícita.
- `external-order-upgrade.test.ts` migra bases históricas y reabre archivos en texto plano y SQLCipher conservando credenciales selladas y evidencia exacta de inbox/recibo/nonce/transición. Una segunda conexión SQLite real mantiene el bloqueo de escritura para ejercitar fallo seguro y reintento exacto tras liberar el bloqueo. `delivery-upgrade.test.ts` conserva campos heredados de entrega sin inventar procedencia.
- `external-order-simulator-cli.test.ts` ejecuta la CLI real contra un endpoint loopback. Un estado HTTP exitoso debe incluir un recibo válido para el evento/pedido enviado; JSON arbitrario y el recibo de otro pedido fallan.
- Las pruebas web `delivery.spec.ts`, `reservations.spec.ts` y `external-orders.spec.ts` ejecutan rutas reales de UI y API y concilian sus propios registros SQLite aislados. Las credenciales del conector nacen en la UI; el cliente sandbox envía eventos firmados exactos por HTTP. El fixture fraccionario declara tanto paso como mínimo. La aserción móvil comprueba límites visibles del diseño tras redimensionar, no solo desbordamiento del documento (de otro modo el contenido recortado podría dar una aprobación falsa). El solapamiento de reservas se rechaza mediante el diccionario real de errores cargado bajo demanda. La navegación al detalle de venta ocurre una sola vez y no debe reabrir el diálogo tras recargar. Guardar una reserva futura selecciona su día local y limpia filtros incompatibles de cola. El recorrido del día siguiente verifica visibilidad, rechazo real por solapamiento y exactamente una reserva sin venta creada por reservar.
- Las pruebas Electron `external-orders.spec.ts` y `reservations.spec.ts` ejercitan conector-a-cobro/entrega y reserva-a-servicio de mesa contra el backend en el mismo proceso, sin escrituras directas a la DB cifrada del runtime. El recorrido de reserva navega de vuelta dentro de la SPA antes de recargar: una navegación completa por sí sola puede ocultar falta de invalidación de caché posterior al commit.
- Los fallos de cumplimiento usan un diccionario cargado por ruta, no los paquetes síncronos de errores de bootstrap. La cola de entregas carga flujos de creación/detalle solo al solicitarlos; el flujo de aprobación del menú de cuenta también es diferido. Los techos del bundle siguen fijos y el recorrido completo de aprobación del gerente verifica sus acciones EN/ES.

Ejecuta estas suites enfocadas durante el desarrollo, y después todas las validaciones de workspace correspondientes, suites completas web/Electron y calificación de recuperación. Aprobar solo los casos enfocados no equivale a un veredicto completo del candidato ni certificación real de proveedor. El simulador de firma y sus límites se documentan en [Pedidos externos](EXTERNAL-ORDERS.md).

## Condiciones laborales efectivas y evidencia privada

La calificación laboral separa la compensación administrada por administradores de la proyección mínima de asignación disponible para gerentes:

- `employment-contract.test.ts` y `employment-contract-storage.test.ts` cubren dinero explícito, períodos efectivos semiabiertos, compensación inmutable, rechazo de solapamientos entre sedes, correcciones de sedes archivadas, reverificación del actor activo y eventos privados atómicos, auditoría segura, outbox solo local y cercas de finalización.
- `employment-contract-upgrade.test.ts` actualiza bases históricas en texto plano y cifradas sin inventar salarios ni modificar asistencia. La contención real de escritura SQLite no deja contrato parcial; dos arranques posteriores conservan registros y aprueban controles de claves foráneas e integridad.
- `workforce.test.ts` cubre límites de tenant y rol, lecturas keyset acotadas, historial privado, proyecciones seguras de gerente, repetición y fallos de reserva. Un trigger real de almacenamiento de idempotencia ejercita el límite de error fuera del decorador de comando, además de fallos de resolvers.
- `employee-schedule-commands.test.ts` ejercita crear/actualizar/cancelar turnos con fallos reales de almacenamiento de finalización, auditoría y outbox, repetición tras fallo después del commit, dispositivos competidores, contención de escritura SQLite y cambios de autoridad/reloj antes del bloqueo de escritura. La cancelación conserva el historial y rechaza versiones obsoletas sin efecto. Los trabajadores con rol visor siguen sin acceso a las API de programación de gerentes.
- La visibilidad de asistencia usa la misma política de selección de trabajadores para listados, filtros, correcciones y exportaciones. `employee-attendance.test.ts` comprueba que cambiar a un trabajador al rol visor no oculta horas históricas a administradores o gerentes autorizados; sigue rechazando acceso del visor a informes y que un gerente seleccione administradores. El recorrido de cambio histórico de rol en `e2e/web/employee-shifts.spec.ts` cambia el rol desde Usuarios, verifica ambos roles autorizados, descarga todas las filas históricas CSV y recarga en español sin reescribir asistencia cruda. Esto no otorga al visor derecho a marcar entrada.
- `TimeClockControl.transport.test.tsx` monta los proveedores reales de tRPC y QueryClient con lecturas de turno/descanso pendientes y demuestra que sus señales de red se abortan al desmontar el menú del operador. Esto evita que una lectura previa al cierre de sesión termine contra una sesión ya revocada; las mutaciones del reloj y el cierre autoritativo de sesión permanecen iguales.
- `EmploymentPanel.test.tsx`, `employmentTypes.test.ts` y las pruebas de resumen de auditoría cubren montos vacíos crudos, cero explícito, costeo mensual oculto, versiones obsoletas, confirmación duplicada, centavos exactos, escape, relevo de roles y conservación de editores modificados tras renovación fallida del contexto y cambio de moneda del tenant.
- El recorrido compartido `e2e/shared/employment-journey.ts` se ejecuta desde `e2e/web/employment.spec.ts` y `e2e/electron/employment.spec.ts`. Crea usuarios y evidencia laboral desde la UI, reemplaza y termina condiciones, inspecciona historial congelado, anula una corrección, recarga en español e inicia sesión como gerente. El gerente nunca debe solicitar contratos privados ni ver controles de compensación. El wrapper del navegador también concilia versiones y eventos de contratos persistidos. La creación consecutiva de usuarios debe comenzar con identidad y contraseña inicial vacías. El gerente crea, edita y cancela un turno de trabajador visor, recarga el historial cancelado en español y verifica el estado activo de navegación. La conciliación SQLite del navegador comprueba versión final y tres eventos mínimos de outbox solo local sin notas de empleado.
- `e2e/web/schedule-recovery.spec.ts` induce un fallo SQLite real acotado al tenant en EN y ES, verifica textos seguros y valores de formulario conservados y compara sobres exactos de comando entre reintentos. Concilia un turno durable, auditoría y outbox solo local después de recargar. Su rastreador continuo de problemas excluye únicamente la solicitud deliberadamente fallida; los demás fallos siguen rechazando la prueba.

El transporte axe explícito de un solo frame de Electron usa las mismas etiquetas WCAG y severidad que el helper del navegador. Rechaza frames hijos antes y después del escaneo en lugar de excluirlos silenciosamente; `accessibility-execution.spec.ts` demuestra que las infracciones graves siguen fallando y que se rechazan frames embebidos. Las auditorías normales del navegador conservan su ruta multiframe.

```sh
pnpm --filter @puntovivo/server run build
./node_modules/.bin/playwright test --config=playwright.web.config.ts \
  e2e/web/employment.spec.ts e2e/web/accessibility-execution.spec.ts --workers=1
pnpm run test:e2e:electron e2e/electron/employment.spec.ts
```

Son contratos de evidencia laboral y costeo de tiempo ordinario, no validación legal de un acuerdo laboral, nómina legal ni sustituto de la matriz completa de calificación de versiones.

### Ausencias operativas de empleados

Los contratos de ausencias usan callers reales del router y bases SQLite aisladas. `employee-time-off.test.ts` cubre opciones acotadas y seguras de empleados para gerente, aislamiento de tenant y rol, aprobación explícita, prohibición de autoaprobación, intervalos de calendario congelados, exclusión recíproca de programación entre sedes, versiones obsoletas, rollback de fallos y repetición del mismo comando. `employee-time-off-upgrade.test.ts` cubre adopción aditiva sin inferir licencias y conserva aprobación/cancelación entre reinicios en texto plano y cifrados. Los casos DST incluyen la medianoche omitida de Santiago.

`e2e/web/time-off.spec.ts` y `e2e/electron/time-off.spec.ts` comparten el mismo recorrido real de gerente de solicitar/aprobar/cancelar, incluido historial privado, aprobación original después de cancelar, recarga en español y aserciones de accesibilidad. La fase de gerente exige que no se envíe ninguna solicitud del directorio de empleados exclusiva de administradores. `e2e/web/time-off-recovery.spec.ts` inyecta un fallo de inserción de evento solo para su tenant aislado de prueba, comprueba el error seguro exacto EN/ES, demuestra rollback y reintenta el mismo sobre para verificar un resultado persistido tras recargar. Solo se admite en diagnósticos del cliente el fallo inyectado correlacionado con precisión.

Estas comprobaciones no son evidencia de derecho legal a licencia, cumplimiento de nómina, manejo de historias clínicas, pruebas humanas de usabilidad ni calificación física de macOS.

### Disponibilidad recurrente efectiva de empleados

- Las pruebas puras de disponibilidad cubren admisión por minuto real, horas DST repetidas/omitidas, límites de medianoche/semana, franjas adyacentes y períodos explícitos no disponibles.
- Las pruebas del router usan escritores reales SQLite para controles de tenant/rol, admisión recíproca de turnos, conflictos de versión, rollback por cerca de almacenamiento, repetición, respuestas perdidas, comandos competidores y cambios de turnos durante comprobaciones previas paginadas. Las pruebas de actualización cubren bases en texto plano y cifradas sin inventar preferencias de empleados.
- Las pruebas de componentes web ejercitan formularios con vigencia por fecha, reconocimiento de semana vacía, selección acotada de empleados por gerente, historial privado, relevo de personal, errores seguros EN/ES e identidad del comando retenida tras fallos de resultado incierto.
- `e2e/shared/availability-journey.ts` ejecuta la UI real web y Electron: un gerente crea una política nocturna de domingo, rechaza un turno fuera de política, programa uno permitido, crea un sucesor efectivo, lo anula explícitamente y lee historial privado tras recargar en español. El wrapper web concilia en SQLite las dos filas de política, cuatro eventos, turno sin cambios y outbox solo local de privacidad mínima.
- `e2e/web/availability-recovery.spec.ts` inyecta un fallo de escritura de evento acotado al tenant, comprueba rollback y textos seguros EN/ES y verifica que el mismo sobre de comando produzca exactamente una decisión tras reintentar y recargar. Los errores HTTP esperados se asocian con la solicitud exacta deliberadamente fallida; los diagnósticos ajenos fallan.

Estos escenarios son evidencia operativa local, no publicación automática de turnos, normas legales de disponibilidad, derecho a licencia, aprobación de nómina ni piloto humano.

### Borradores recurrentes de turnos y publicación explícita

- Las pruebas del generador cubren cadencia acotada, anclas ISO de lunes, saltos/repeticiones DST, límites nocturnos de horas reales, identidad estable de regla/fecha y rechazo de solapamiento.
- Las pruebas de router y migración cubren publicación atómica de múltiples turnos, instantáneas inmutables, atribución exacta de actor de eventos, coherencia de lectura en DB compartida, versiones obsoletas, cambios de ausencia/disponibilidad durante admisión, contención de escritura, repetición, rollback y adopción histórica cifrada/texto plano sin completado retroactivo.
- Las pruebas React cubren edición de borradores, reconocimiento explícito, conservación de versiones mostradas tras fallos, bloqueos de acciones pendientes, relevo de personal, paginación por sede, vista previa acotada y errores privados de lectura con rechazo seguro.
- `e2e/shared/schedule-plans-journey.ts` ejecuta el mismo ciclo del gerente en web y Electron: crea un borrador de dos turnos, lo regenera, publica explícitamente, recarga el horario operativo, rechaza una publicación conflictiva, descarta ese borrador y recarga la evidencia congelada en español. También vuelve a un administrador para inspeccionar resúmenes de auditoría de privacidad mínima en EN/ES.
- El wrapper web concilia versiones del plan, cinco eventos inmutables, dos vínculos exactos ocurrencia/turno, duración programada real, auditoría mínima y filas de sincronización solo local contra SQLite. La publicación rechazada intencionalmente permite solo su conflicto HTTP exacto y diagnóstico asociado del navegador; otros errores fallan.
- Ambos wrappers conservan capturas y axe comprueba el borrador real y la vista previa persistida. Los tenants nuevos entran a configuración de administrador en `/company`; las decisiones exitosas del plan abren una vista previa persistida que debe cerrarse antes de navegar entre pestañas.
- Electron ejecuta el ciclo de gerente y la auditoría de administrador como fixtures separados por actor, con el límite HTTP predeterminado de 100 solicitudes aún habilitado. Concatenar rápidamente toda la configuración, cambios de rol y recargas puede saturar ese límite; la división es cobertura funcional, no calificación de un presupuesto agregado de tráfico.
- `global-rate-limit-transport.test.ts` conserva el límite predeterminado, aislamiento IP, rechazo de mutaciones y `Retry-After`, y comprueba un error tRPC decodificable en lugar del error incompatible de Fastify con valor de texto. La regresión del transporte cliente verifica que un límite de solicitudes no reintente la solicitud ni expire un token activo. Esto no afirma recuperación de bootstrap de autenticación durante una recarga saturada.

Los planes recurrentes no establecen horas trabajadas, aprobación de nómina, cumplimiento legal, compatibilidad física de macOS ni calificación humana de usabilidad.

### Intercambios de turnos de empleados sujetos a consentimiento

- `employee-shift-swaps.test.ts` cubre versiones exactas de turnos publicados, propiedad del solicitante, consentimiento del destinatario, aprobación independiente, reclamaciones activas, decisiones finales conflictivas, actores archivados o revocados, admisión por ausencia y disponibilidad, linaje atómico de reemplazo, repetición, contención de escritura y evidencia privada.
- `employee-shift-swaps-upgrade.test.ts` y la matriz compartida de adopción laboral cubren bases nuevas e históricas en texto plano y SQLCipher. La adopción no crea solicitudes, reclamaciones ni turnos de reemplazo y permanece estable entre reinicios.
- Las pruebas React mantienen la ruta de autoservicio del empleado separada de la autoridad del gerente sobre turnos, exigen reconocimiento explícito del par congelado, restablecen estado privado al relevar personal y conservan mensajes seguros EN/ES de conflicto.
- `e2e/shared/shift-swap-journey.ts` ejecuta el mismo recorrido de tres actores en web y Electron. Un cajero solicita un par exacto, el destinatario acepta en español y un administrador independiente aprueba antes de que el solicitante recargue la versión final. El wrapper web concilia directamente en SQLite ambos originales cancelados, dos reemplazos, eventos inmutables atribuidos a actor, reclamaciones liberadas y tres filas de outbox solo local. La evidencia genérica de auditoría y sincronización no contiene motivo privado, notas de turnos ni huella congelada.

Un intercambio es una decisión operativa de programación, no prueba de consentimiento del empleado bajo la legislación laboral local, cumplimiento de convenciones colectivas ni tratamiento de nómina.

### Conciliación explícita entre lo planeado y lo real

- `employee-attendance-reconciliation.test.ts` mantiene un plan terminado en `needs_review` hasta que un gerente registre un resultado explícito de asistencia o inasistencia. Cubre diferencias conscientes de correcciones, reclamaciones exclusivas de asistencia, eventos privados inmutables, instantáneas congeladas de plan, versiones obsoletas, rechazo temprano de inasistencia, límites de tenant/rol, sincronización solo local y triggers de integridad de base.
- `employee-attendance-reconciliation-upgrade.test.ts` y `workforce-migration-adoption.test.ts` cubren bases nuevas e históricas en texto plano y SQLCipher, reinicio repetido, verificación de texto cifrado y la regla de que una migración nunca inventa relaciones entre plan y marcación.
- `labor-costing.test.ts` calcula precio solo para la ventana semiabierta exacta del informe, divide límites de fechas contractuales en la zona horaria congelada, maneja DST y descansos que cruzan límites, conserva huecos contractuales y monedas mixtas, rechaza condiciones superpuestas y convierte dinero inseguro de filas o agregados en evidencia explícitamente no disponible. Una prueba de propiedades demuestra que ventanas adyacentes particionan la misma asistencia sin doble conteo.
- `PlanActualPanel.test.tsx` cubre entrada explícita de evidencia/motivo, inasistencia sin identidad de asistencia, costo operativo ordinario solo para administrador, desbordamiento del rango seguro e invalidación del horario semanal después de que un plan se vuelve inmutable. `TeamSchedulePage.test.tsx` verifica que turnos conciliados expongan evidencia histórica sin acciones de editar ni cancelar.
- `e2e/shared/attendance-reconciliation-journey.ts` ejecuta empleados, condiciones por hora y planes creados por administrador, marcación de entrada/salida de empleado, decisión de asistencia, inasistencia de semana anterior, controles congelados de horario, recarga en español, privacidad de auditoría genérica y vista de gerente sin compensación. El wrapper del navegador verifica directamente en SQLite ambas conciliaciones, marcación cruda cerrada, eventos privados atribuidos a actor, monto contractual, auditoría mínima y sincronización solo local. El mismo recorrido UI se ejecuta contra renderer con sandbox, servidor Fastify en el mismo proceso y base cifrada de Electron.

La proyección de costos se rotula deliberadamente como evidencia operativa ordinaria. No es nómina legal: no calcula recargos por horas extra o festivos, prestaciones, impuestos, retenciones, aportes a seguridad social ni aprobación legal.

### Evidencia de prenómina de Colombia

- `payroll-profiles.test.ts`, `payroll-periods.test.ts`, `payroll-runs.test.ts` y `payroll-router.test.ts` cubren autoridad de tenant/sede solo de administrador, reemplazo efectivo de perfil, períodos semiabiertos no superpuestos, una ejecución ordinaria, repetición idempotente, versiones obsoletas, rollback transaccional, revisión/aprobación inmutable, ajustes solo manuales y errores seguros de transporte.
- `policy.test.ts` y `calculator.test.ts` congelan el perfil efectivo de fuentes/tasas de Colombia 2026 y ejercitan fechas de transición, redondeo monetario, rangos de aportes, clases ARL, salario integral, retención, transporte, bloqueos explícitos y desbordamiento. Estas pruebas validan la aritmética implementada; no son un concepto legal.
- Las regresiones de autoridad incluyen empleados cuyo perfil/contrato se solapa solo con parte de un período, trabajadores históricos inactivos, tokens exactos de preparación, cambios de perfil/contrato entre preparación y commit, asistencia superpuesta, dos trabajadores por hora cargados desde una sola instantánea acotada y cálculo de ajustes desde el contrato aprobado congelado en lugar de condiciones actuales mutables.
- `payable-days.test.ts` liquida cada mes de 2026 a 2028 por día, semana, quincena y mes y exige exactamente 30 días; `payroll-runs.test.ts` cubre el límite mensual frente a liquidaciones anteriores, incluidas las congeladas antes de que existiera.
- `payroll-storage.test.ts`, pruebas de seguimiento/paridad de migraciones y la matriz histórica de adopción cubren triggers SQLite inmutables, claves foráneas, bases nuevas y parcialmente adoptadas, reinicios repetidos, texto plano y SQLCipher y la regla de que la migración nunca inventa perfil, período, ejecución ni resultado.
- `e2e/shared/payroll-journey.ts` configura Colombia, crea empleado, condiciones laborales, perfil de nómina, período, ejecución ordinaria y revisión inmutable enteramente desde la UI. Su wrapper web verifica totales SQLite exactos, privacidad de auditoría genérica, ausencia del outbox de sincronización, recarga, EN/ES, axe, capturas y diagnósticos limpios del cliente. El wrapper Electron repite el mismo recorrido mediante renderer con sandbox y servidor Fastify en el mismo proceso.
- `e2e/web/payroll-hourly.spec.ts` congela un intervalo real de asistencia de un segundo, mantiene las horas derivadas del servidor como solo lectura en UI, envía el segundo entero autoritativo sin conversión de ida y vuelta por horas decimales y verifica directamente en SQLite `ordinaryWorkedSeconds`, bruto y neto congelados.

Esta evidencia califica únicamente el flujo interno de preparación. La revisión legal, PILA, nómina electrónica DIAN, un adaptador real de proveedor, ejecución bancaria/de pagos, instalación de paquetes firmados, cobertura física Sequoia/Tahoe y un piloto supervisado de nómina siguen siendo controles externos.

### Recuperación de autenticación y carreras de respuestas tardías

Las suites enfocadas de autenticación ejercitan recuperación bloqueada tras límites de solicitudes de salud, renovación y verificación de identidad, interrupciones de servicio y pérdida de red. Los períodos de espera requieren un reintento explícito, la UI vinculada a la identidad permanece ausente y los carritos conservan su propietario original. Las pruebas de respuestas diferidas cubren renovación del renderer, verificación de token de escritorio y escrituras de estado sellado Hub frente a limpieza, login de reemplazo y renovación concurrente. Un éxito o rechazo tardío no debe instalar, devolver ni eliminar la autoridad de otro operador.

Los recorridos de recuperación web y Electron inyectan deliberadamente un fallo de transporte antes de reintentar contra la autoridad real y recargar el carrito restaurado. Web cubre EN/ES y verifica existencias SQLite sin cambios; Electron usa la ruta real de reanudación de main y productos creados desde UI. Otro recorrido del navegador conserva la cookie httpOnly anterior, elimina su par CSRF, elige reingreso explícito y exige bootstrap seguro antes de un login nuevo. Estos fallos inyectados no afirman un recorrido real de agotamiento del límite de solicitudes: la suite de transporte del servidor fija por separado el predeterminado de producción de 100 solicitudes y la política de origen/encabezados. No se agrega excepción global de consola o respuestas para estos escenarios; solo el límite inyectado único es aceptado por su propio recorrido.

Los recorridos de cambio de contraseña ejecutan el diálogo diferido de cuenta, inician sesión con la credencial nueva y recargan. Electron comprueba además que el puente real de reanudación no devuelva token entre revocación y reingreso y vuelva a recibir un token verificado después de un login nuevo. Las pruebas del proveedor cubren comandos rechazados, finalización tardía después de otro login, limpieza de credenciales selladas y fallos de almacenamiento. Las pruebas del store real del carrito demuestran que su restablecimiento en memoria precede a una escritura fallida de persistencia. Las pruebas de medición de tareas cubren entrega al propietario actual y suprimen muestras anónimas, de identidad reemplazada y lotes en cola después de revocación. Las pruebas normales de cierre de sesión también mantienen su respuesta pendiente y comprueban cercado de limpieza de tareas antes de desmontar, sin borrar el bearer necesario para aparcar trabajo del servidor. Las respuestas tardías de renovación no pueden reinstalar credenciales durante ese cierre pendiente. Las aserciones HTTP/consola siguen siendo estrictas.

### Contrato de propiedad de instalación vacía

`installation-setup.test.ts` ejercita validación real tRPC/SQLite, CSRF explícito previo al login, transporte loopback, rotación de capacidad, rollback, adopción histórica y conexiones competidoras a la base. La suite IPC sin Electron comprueba identidad de ventana principal/frame/origen y fallos seguros de transporte.

`e2e/web/installation-setup.spec.ts` crea bases vacías independientes mediante un servidor Fastify real propiedad de un proceso hijo; las solicitudes API del navegador se reenvían sin fabricar respuestas. Los recorridos EN/ES crean al propietario real desde UI, retroceden entre pasos, inician sesión, recargan y concilian SQLite. Las identidades demo normales de la suite web ahora se siembran explícitamente con el arnés de pruebas, no con el arranque interactivo del runtime. El recorrido de primer uso de Electron usa `emptyInstallation: true`, no una identidad sembrada copiada. Estas comprobaciones no reemplazan instalación firmada, cobertura física de versiones macOS ni un piloto de aceptación de operadores.

### Conciliación minorista del primer propietario

El recorrido compartido `e2e/shared/first-owner-retail-journey.ts` ejecuta la misma ruta de operador sin semilla en web (EN/ES) y Electron: reclamar propiedad, introducir datos comerciales sintéticos, configurar IVA y las cuatro secuencias de documentos, importar un producto con existencias iniciales, abrir un cajón, completar una venta en efectivo, recargar su historial persistido, cerrar por denominaciones y recargar existencias. Cada escritura comercial usa la UI y el backend tRPC real; ningún fixture inserta propietario ni venta.

El oráculo SQLite independiente de solo lectura comprueba tanto la base cifrada de escritorio como la base web aislada: total COP 11,900, IVA congelado COP 1,900, costo unitario COP 6,000, cuatro unidades restantes, un avance de numeración y saldo cerrado de caja COP 11,900 sin diferencia. También comprueba auditoría de propiedad y claves foráneas. Las capturas cubren importación, venta persistida y existencias.

Son recorridos funcionales acelerados, no pruebas de carga a la tasa predeterminada: el servidor vacío aislado usa la misma tolerancia HTTP global exclusiva de pruebas que los arneses existentes web/Electron. Los límites de producción y sus pruebas de seguridad no cambian. El banner de configuración global describe requisitos pendientes; cada operación conserva sus propias comprobaciones autoritativas de preparación.

### Valores contables exactos del inventario

Las suites de valor contable ejecutan transacciones SQLite reales para transformaciones fraccionarias, cadenas de venta/borrador/devolución parcial/anulación, recepciones y reversos de proveedor, cambio de precio en tránsito, sustituciones de identidad y aprobación de conteos. Distinguen montos de factura de inventario y costo comercial, conservan centavos residuales y rechazan cambios de base de valoración sin escrituras parciales. Las suites de almacenamiento y actualización cubren límites de enteros seguros, evidencia heredada que admite nulos, pares coherentes cantidad/valor, bases históricas en texto plano y cifradas, conservación de claves foráneas, identificadores de filas FTS y triggers restaurados.

`e2e/web/inventory-tracking-value.spec.ts` ejercita el editor real EN/ES de productos y las superficies de lectura de inventario mediante UI, tRPC, SQLite y recarga. Demuestra que saldos opuestos por sede no pueden ocultarse tras un total global cero, que el operador ve textos traducidos de conflicto que permiten actuar y que los centavos de lotes adoptados y el cero conocido no se reconstruyen desde costos unitarios redondeados.
`e2e/web/sync-inventory-policy.spec.ts` verifica que los incidentes bloqueados de recuperación conserven su evidencia y expongan solo acciones autorizadas por el servidor.

Estas pruebas califican los flujos locales ejercitados, no sincronización remota multimaestro, instalación firmada, hardware ni certificación regulatoria. Las ejecuciones nuevas deben identificar su candidato; los logs históricos exitosos no validan un checkout reconstruido o editado después.
