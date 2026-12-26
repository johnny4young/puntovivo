# 0015: conteos minoristas y reposición

**Idioma:** Español · [English](../../architecture/0015-retail-counts-and-replenishment.md)

> Estado: aceptada
> Fecha: 31 de agosto de 2026

## Contexto

Un ajuste registra delta, pero no prueba conteo de productos definidos sin ver
el libro, envío completo a revisión ni conciliación con instantánea inicial.
Reutilizarlo perdería flujo y dejaría que ventas/recepciones concurrentes cambien
silenciosamente el significado de discrepancia.

Mínimo es umbral, no orden automática: no elige proveedor, gasto ni stock entrante
sin decisión humana. Ignorar órdenes abiertas duplicaría sugerencias ya planeadas.

## Decisión

### Agregado de conteo físico

- `inventory_count_sessions` conserva ciclo, actores y cancelación por sede;
  `inventory_count_lines` inicializa producto, unidad base, saldo firmado
  exacto, revisión monotónica y costo al crear, y actualiza la instantánea viva
  de la sede cuando el operador guarda por primera vez esa línea (o guarda un
  reconteo). Ediciones posteriores sobre una línea `pending` ya guardada nunca
  reescriben su instantánea. La ventana física entre contar en estante y
  digitar en pantalla queda documentada como límite operativo cubierto por
  reconteo si ocurre un movimiento en ese lapso.
- Cada línea mantiene su estado (`pending`, `approved`, `recount_required`,
  `cancelled`). El modo ciego opera por línea: `counting`, `recount_required`
  y `cancelled` ocultan esperado, diferencia, costo y series no escaneadas tanto
  en API como en `sync_outbox`. Enviar opera solo sobre líneas activas
  (`pending`/`recount_required`) y congela sus diferencias para revisión.
- Sesión y líneas usan versiones CAS y el modal web serializa los autoguardados
  en una sola cola sin bloquear campos ni pisar borradores; si el primer
  autoguardado falla, Enviar queda bloqueado hasta reconfirmación explícita.
  `BEGIN IMMEDIATE` serializa la creación; líneas ya aprobadas o canceladas
  liberan de inmediato sus productos para nuevos conteos.
- Todo escritor avanza `inventory_balances.version`, separado de `sync_version`.
  Aprobar evalúa cada línea `pending` bajo su propio `SAVEPOINT` SQLite. Las
  líneas válidas aprueban aplicando su entrada `initial_inventory` y ajuste con
  valoración global viva en transacción (`readProductValuation` +
  `applyProductValueDelta`), evitando que actividad o cambios de costo en otras
  sedes bloqueen este conteo. Las líneas afectadas revierten solo su savepoint,
  guardan evidencia previa en auditoría, pasan a `recount_required`
  (reinstantaneando lotes/series elegibles) y devuelven la sesión a `counting`
  sin perder las líneas ya aprobadas.
- Cada línea aprobada escribe un registro `initial_inventory` físico; solo
  diferencia no nula (o variación monetaria entre lotes) actualiza
  `inventory_balances` y registra ajuste. Estado, evidencia, auditoría, sync
  manual, resultado e idempotencia confirman juntos.
- `inventory.cancelCountSession` cancela con motivo obligatorio las líneas
  pendientes desde `counting` (o desde `submitted` cuando ya existen líneas
  aprobadas). Sin líneas aprobadas cierra como `cancelled` manteniendo el modo
  ciego; con aprobación parcial conserva las aprobadas, marca el resto como
  `cancelled` y cierra como `approved`. Rechazar (`inventory.rejectCountSession`)
  solo aplica a sesiones `submitted` sin líneas aprobadas.
- Admite ordinarios e hijos de variante vendibles; excluye servicios, padres,
  lotes y series porque una cantidad no reconstruye identidades.

### Proyección y borrador de reposición

- Por sede calcula `max(on_hand - reserved, 0)` y agrega base pendiente de
  órdenes borrador, enviadas y parcialmente recibidas, restando recepción
  completada vinculada una sola vez.
- Solo producto activo con stock y mínimo positivo. Cierra brecha al mínimo;
  no pronostica ni implementa punto de reorden, stock de seguridad o proveedor recomendado.
- Operador elige proveedor y líneas admisibles. Aceptar crea orden ordinaria
  `draft`: asigna número estable para auditoría/replay, sin stock, deuda ni pago;
  no puede recibirse.
- Gerente/admin envía explícitamente antes de recepción. Ambos descartan borrador;
  solo admin anula enviada. Permiso/estado se revalidan bajo escritor para que
  enviar concurrentemente no amplíe autoridad del gerente.
- Lotes/series pueden planear cantidades sin identidades aún inexistentes;
  recepción exige asignación exacta completa antes de tocar stock. Padres y servicios se excluyen.

## Consecuencias

- Control diario tiene estados auditables, no ajuste sin revisar.
- Seguir vendiendo puede obligar a reiniciar conteo; se prefiere corrección a
  incorporar movimiento posterior silenciosamente.
- Un gerente puede contar y aprobar en tienda pequeña; registra actores
  diferentes cuando los hay, sin imponer segregación de funciones.
- Borradores activos suprimen sugerencia duplicada; descartar la devuelve si sigue faltante.
- No hay conteos físicos por lote/serie, compras automáticas, pronóstico,
  optimización de proveedor ni aceptación externa.
- [ADR-0018](0018-lot-procurement-and-transformations.md) controla procedencia
  de recepción/devolución/transferencia/transformación, sin cambiar exclusión del conteo agregado.

## Alternativas rechazadas

- **Ajuste directo:** pierde hoja ciega, envío, revisor y protección de instantánea.
- **Recalcular al aprobar:** altera observación y oculta venta/recepción concurrente.
- **Contar identidades agregadas:** inventa qué lotes/series existen y rompe FEFO,
  garantía, retiro o procedencia.
- **Orden enviada por cada faltante:** convierte consejo en compra sin revisión.
- **Ignorar órdenes borrador/abiertas:** duplica necesidad y exagera compra.
- **Gerente anula cualquier orden:** elimina evidencia comprometida; solo borradores tienen permiso ampliado.

## Verificación

- `packages/server/src/__tests__/inventory-counts.test.ts`
- `packages/server/src/__tests__/orders.test.ts`
- `packages/server/src/__tests__/migrations.test.ts`
- `packages/server/src/__tests__/perf-store-profile.test.ts`
- `apps/web/src/features/inventory/InventoryControlPanel.test.tsx`
- `apps/web/src/features/orders/OrderDetailsModal.test.tsx`
- `e2e/web/business.spec.ts`
- `operator-journeys.json`
- `pnpm run ci:server`
- `pnpm run ci:web`
- `pnpm run test:e2e:web`
