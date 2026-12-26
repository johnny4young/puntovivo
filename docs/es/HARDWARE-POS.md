# Hardware del punto de venta

**Idioma:** Español · [English](../HARDWARE-POS.md)

Puntovivo mantiene los efectos de hardware fuera de la transacción de venta.
Una venta completada queda persistida antes de intentar imprimir, abrir el
cajón, procesar el lector o actuar sobre una terminal. Los fallos de hardware
se registran en cola, son observables y se pueden recuperar.

## Límite actual de soporte

| Dispositivo o transporte            | Estado actual                                                                                    |
| ----------------------------------- | ------------------------------------------------------------------------------------------------ |
| Impresora del sistema               | Implementada mediante el límite de impresión de Electron.                                        |
| ESC/POS por TCP                     | Implementado con validación del destino e informe de errores.                                    |
| ESC/POS directo por USB             | No implementado; la configuración no debe afirmar que está soportado.                            |
| ESC/POS directo por puerto serie    | No implementado; la configuración no debe afirmar que está soportado.                            |
| Cajón RJ11 mediante ESC/POS         | Implementado si el transporte de la impresora seleccionada admite el pulso del cajón.            |
| Báscula serial                      | La app de escritorio lee básculas continuas, Toledo 8217 y ENQ por equipo.                       |
| Lector de códigos USB HID           | Implementado como entrada de teclado, con protección del foco del cajero.                        |
| Cámara del teléfono                 | Lee códigos en el navegador del teléfono, con decodificador propio y linterna; nada sale de él.  |
| Terminal de pago manual             | Implementada como registro de un medio de pago manual.                                           |
| SDK/API de terminal de un proveedor | Existe el punto de integración; ningún proveedor está homologado para producción.                |
| Puente local de cliente Hub         | Implementado como puente IPC de renderer a main que envía bytes localmente sin acceso a la base. |

## Arquitectura

- La configuración y el estado de dispositivos se limitan al negocio y a la sede.
- La bandeja de hardware registra efectos reintentables y estados finales.
- El renderer nunca abre sockets ni dispositivos nativos directamente.
- El preload de Electron expone APIs invoke/handle limitadas; main controla el transporte local.
- El puente de un cliente Hub puede imprimir o abrir el cajón localmente, pero
  no escribir tablas de ventas, caja, inventario, fiscalidad, diario o sincronización.
- Un fallo de impresora o cajón no debe revertir una venta confirmada.
- Las acciones de prueba y diagnóstico deben ser auditables y estar protegidas por rol.

## Áreas principales de implementación

- `packages/server/src/services/peripherals/`: contratos, registro, worker,
  transportes, política de destinos y controladores.
- `packages/server/src/db/schema/hardware.ts`: persistencia de periféricos y bandeja de hardware.
- `apps/desktop/src/main/peripherals/`: puente local y transporte Electron.
- `apps/desktop/src/main/ipc/peripherals.ts`: registro y validación IPC.
- `apps/desktop/src/main/scale/` e `ipc/scale*.ts`: protocolos de báscula serial,
  lector y selección por equipo ([ADR-0039](./architecture/0039-serial-scale-reader.md)).
- `apps/web/src/features/peripherals/`: configuración administrativa y pruebas.

## Requisitos de homologación física

Un dispositivo solo tiene soporte validado cuando un candidato a release demuestra:

1. Impresión, corte, pulso de cajón, reconexión, tiempo de espera y comportamiento ante trabajos duplicados.
2. Escaneo a velocidad de caja, restauración del foco y manejo de escaneos duplicados.
3. Pérdida de energía y reinicio de la aplicación con trabajos de hardware pendientes.
4. Alternativas seguras que conservan la venta e informan qué falló.
5. Modelo, firmware, sistema operativo, conexión y pasos de recuperación en una matriz de soporte mantenida.
6. Cancelación, tiempo de espera, respuesta duplicada y política de riesgo sin conexión para cada proveedor de pagos anunciado como soportado.

Sigue las verificaciones de candidatos a release de [TESTING.md](TESTING.md).
Los requisitos pendientes de hardware y pagos se resumen en
[PROJECT-STATUS.md](PROJECT-STATUS.md).

## Matriz comunitaria de hardware

Los estados siguientes mantienen la separación entre reportes comunitarios y
homologación física oficial:

- **Homologado (candidato a release)**: cumplió los seis criterios anteriores
  con evidencia reproducible. Ningún modelo tiene este estado todavía.
- **Reportado por comunidad**: probado en una tienda o laboratorio por un
  operador o técnico y documentado en
  [GitHub Discussions #863](https://github.com/johnny4young/puntovivo/discussions/863).
  No equivale a certificación comercial.
- **Se buscan reportes**: modelos comunes en comercios latinoamericanos cuyo
  transporte ya está implementado y donde los reportes de campo son bienvenidos.

| Categoría | Modelos frecuentes de referencia | Transporte / protocolo | Estado | Notas |
| --- | --- | --- | --- | --- |
| Impresora térmica 80 mm | Epson TM-T20III, Epson TM-T88V | ESC/POS por TCP o impresora del sistema | Se buscan reportes | Validar corte automático, pulso RJ11 y reconexión de red. |
| Impresora térmica económica 58/80 mm | Xprinter XP-58, Xprinter XP-80 / XP-N160II | Impresora del sistema o ESC/POS por TCP | Se buscan reportes | Verificar ancho imprimible (48 mm / 72 mm) y acentos en español. |
| Cajón monedero | Cajón estándar RJ11 conectado a impresora ESC/POS | Pulso de cajón mediante impresora ESC/POS | Se buscan reportes | Confirmar apertura únicamente en cobros y aperturas autorizadas. |
| Lector de código de barras | Lectores USB HID (teclado) 1D/2D genéricos y Honeywell / Zebra HID | Entrada de teclado USB HID | Se buscan reportes | Probar escaneo rápido consecutivo y restauración de foco en `/sales`. |
| Báscula serial | Básculas con salida continua, protocolo Toledo 8217 o ENQ | Puerto serie en la app de escritorio | Se buscan reportes | Verificar estabilidad de lectura y peso manual de respaldo. |

Para agregar o actualizar un modelo en esta tabla, responda en
[GitHub Discussions #863](https://github.com/johnny4young/puntovivo/discussions/863)
indicando marca, modelo exacto, firmware (si aplica), conexión, sistema
operativo, versión de Puntovivo, funciones probadas y pasos de recuperación ante
fallos.
