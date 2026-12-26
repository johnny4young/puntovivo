# Piloto en tienda en 7 días

**Idioma:** Español · [English](../PILOT-7-DAYS.md)

Esta guía de una página ayuda a dueños de negocio, administradores y contadores
a evaluar Puntovivo durante **7 días en paralelo**, sin apagar ni modificar su
sistema de punto de venta actual.

> **Límite de alcance**: use este piloto para validar velocidad de caja, control
> de efectivo, inventario por sede, recibos y cierres. Como se documenta en
> [PROJECT-STATUS.md](./PROJECT-STATUS.md), la emisión fiscal oficial en
> producción y la homologación física de hardware aún no están cerradas; por eso
> el piloto corre en paralelo a su operación fiscal vigente.

## Antes de empezar (15 minutos)

1. Instale la aplicación de escritorio en un equipo de prueba o ejecute el stack
   local siguiendo el [README](../../README.md#inicio-rápido) y la
   [guía de acceso](./LOGIN_GUIDE.md).
2. Cree su negocio real de prueba (o importe una muestra representativa de 30 a
   100 productos desde CSV).
3. Guarde sus cinco códigos de recuperación de administrador en un lugar seguro.
4. Si va a probar impresora térmica, lector USB o báscula, revise primero el
   soporte vigente en [HARDWARE-POS.md](./HARDWARE-POS.md).

## Plan de 7 días en paralelo

| Día | Objetivo operativo | Qué verificar |
| --- | --- | --- |
| **Día 1** | Configuración mínima y catálogo muestra | Perfil del negocio, impuestos, 30–100 productos reales con código de barras y precios, y una sede activa. |
| **Día 2** | Cobro rápido en caja | Escanee productos en `/sales` o `/touch`, pruebe cantidad (`Alt+C`), descuento (`Alt+D`), ventas suspendidas y efectivo con vueltas sugeridas. |
| **Día 3** | Medios de pago y recibos | Registre ventas con transferencia QR, pago dividido y crédito con abono en caja; entregue recibo impreso o por WhatsApp bajo control del operador. |
| **Día 4** | Inventario, compras y devoluciones | Registre una compra con documento adjunto, una devolución por recibo y revise existencias y kardex en la sede. |
| **Día 5** | Relevo de turno y cierre guiado del día | Realice un relevo con conteo ciego por denominaciones, cierre el día desde `Hoy` y comparta el resumen con el dueño. |
| **Día 6** | Operación sin internet y recuperación | Desconecte el equipo de internet, complete 5 ventas, vuelva a conectar y ejecute un respaldo cifrado con simulacro de restauración. |
| **Día 7** | Revisión con el contador y decisión | Exporte reportes de ventas, cierres y rentabilidad; contraste totales contra su POS actual y anote brechas reales. |

## Lista de verificación al finalizar el día 7

- [ ] El equipo de caja pudo cobrar y dar vueltas sin bloquearse ni consultar documentación.
- [ ] El saldo esperado del cierre guiado coincidió con el efectivo físico y las transferencias recibidas.
- [ ] El respaldo cifrado se generó y se verificó mediante un simulacro de restauración.
- [ ] El contador revisó los reportes y los formatos exportados disponibles.
- [ ] El hardware probado (impresora, cajón, lector o báscula) quedó documentado.

## Compartir resultados y pedir ayuda

- **Dudas durante el piloto**: abra una consulta en [GitHub Discussions (Q&A)](https://github.com/johnny4young/puntovivo/discussions/categories/q-a).
- **Hardware probado**: publique su modelo, conexión y resultado en el [hilo comunitario de hardware POS](https://github.com/johnny4young/puntovivo/discussions/863).
- **Errores reproducibles o fallos de instalación**: consulte [TROUBLESHOOTING.md](./TROUBLESHOOTING.md) o abra un [reporte de error](https://github.com/johnny4young/puntovivo/issues/new/choose).
