# 0041: snapshot canónico único de Drizzle

**Idioma:** Español · [English](../../architecture/0041-single-canonical-drizzle-snapshot.md)

> Estado: Aceptado
> Fecha: 2026-12-01

## Contexto

`drizzle-kit generate` (0.31) escribe el esquema completo en un
`meta/NNNN_snapshot.json` nuevo por cada migración: unas 40,000 líneas y 1.2 MB
para 220 tablas. Git cuenta entero un archivo nuevo, así que una migración que
agrega una columna producía una pull request de más de 40,000 líneas, y `meta/`
había crecido a 117 archivos y 81 MB. Cada test de actualización que copia la
carpeta de migraciones también pagaba esos 81 MB.

Solo importa el snapshot más reciente. Para generar, drizzle-kit lista `meta/`
sin los archivos que empiezan por `_`, los ordena y compara el esquema contra
el último. El migrador en tiempo de ejecución nunca lee snapshots: lee
`meta/_journal.json` y los archivos `.sql`.

## Decisión

- `packages/server/src/db/migrations/meta/` contiene exactamente
  `_journal.json` y `latest_snapshot.json`. Los archivos SQL y el journal no
  cambian, así que las bases instaladas no se ven afectadas.
- Las migraciones se generan solo con
  `pnpm --filter @puntovivo/server run db:generate -- --name=<name>`
  (`packages/server/scripts/generate-migration.mjs`). El wrapper corre
  drizzle-kit en sitio con `drizzle.config.ts`. drizzle-kit lee
  `latest_snapshot.json` como snapshot previo porque es el único archivo sin
  guion bajo inicial. Luego el wrapper promueve el snapshot numerado nuevo sobre
  `latest_snapshot.json` y lo borra.
- El snapshot se escribe en forma canónica: claves de objetos ordenadas
  recursivamente, arrays en su orden, indentación de dos espacios y LF final.
  drizzle-kit no ordena las claves de forma estable, así que una migración
  `--custom` sin cambios de esquema reescribía 2,237 líneas. En forma canónica
  cambia 2 líneas (`id` y `prevId`), y una columna nueva, +9/-2.
- El wrapper falla cerrado. Rechaza `--config`, `--out`, `--schema`,
  `--dialect`, `--prefix`, `--driver` y `--casing`. Se niega a correr sin
  `latest_snapshot.json`, porque drizzle-kit compararía contra un esquema vacío
  y volvería a crear todas las tablas. Escribe con un archivo temporal que
  empieza por guion bajo y un rename atómico.
- `latest_snapshot.json` está marcado como `linguist-generated` e ignorado por
  Prettier, porque el wrapper es su único escritor.

### Alternativas descartadas

- **Staging en la carpeta temporal del sistema.** drizzle-kit 0.31 lee los
  snapshots con `./${path}`, así que un `out` absoluto falla con `ENOENT`. En
  Windows la carpeta temporal puede estar en otra unidad, y un config temporal
  fuera del paquete no se carga.
- **Drizzle 1.0.** El release candidate sigue escribiendo un `snapshot.json`
  completo por migración, así que el problema del diff continúa.
- **Ningún snapshot.** drizzle-kit generaría todas las tablas desde cero.

## Guardas

Sin cadena de `prevId`, tres chequeos mantienen de acuerdo `schema.ts`, el
snapshot y el SQL:

- `scripts/check-migration-chain.mjs` (`ci:shared`) compara el journal con los
  archivos SQL y rechaza cualquier archivo de `meta/` distinto de los dos de
  arriba, incluido un snapshot numerado que deje un `drizzle-kit generate`
  directo.
- `schema-snapshot-drift.test.ts` (`ci:server`) compara `schema.ts` con
  `latest_snapshot.json` usando `drizzle-kit/api` y exige cero sentencias.
- `schema-vs-effective-db.test.ts` (`ci:server`) aplica el SQL a una base vacía
  y la compara con el snapshot.

Un snapshot resuelto a mano, o un cambio de esquema sin migración, falla en
alguno de estos chequeos.

## Ramas con una migración del formato anterior

Una rama que ya trae `NNNN_<tag>.sql` y `meta/NNNN_snapshot.json` hace rebase
sobre `main` y corre `db:generate`:

```bash
git rebase origin/main
pnpm --filter @puntovivo/server run db:generate
```

El wrapper adopta el snapshot numerado si corresponde a la última entrada del
journal, su archivo SQL existe, su `prevId` es igual al `id` de
`latest_snapshot.json` y cada tabla, índice y columna que su contenido cambia
sobre `latest_snapshot.json` aparece en ese SQL. Un `prevId` correcto no
demuestra por sí solo que el snapshot de la rama incluya lo que `main` cambió
desde entonces. Después drizzle-kit informa que no hay cambios de esquema. El `.sql` nunca se regenera, así que se conservan los cambios de datos
escritos a mano y el `tag`/`when` del journal. En cualquier otro caso el
wrapper se detiene sin cambiar nada y la migración se debe generar de nuevo
sobre `main`. Una rama apilada sobre otra ya adoptada puede traer el mismo
snapshot de vuelta después del rebase; el wrapper lo borra si coincide con
`latest_snapshot.json`.

Dos ramas que agregan una migración cada una siguen chocando, ahora en las
líneas `id`/`prevId` de `latest_snapshot.json` y en `_journal.json`. La segunda
rama regenera sobre `main`; nunca resuelve el snapshot a mano.

## Consecuencias

- Una pull request con migración muestra el cambio de esquema, no 40,000
  líneas, y `meta/` se queda en unos 1.2 MB en lugar de crecer 1.2 MB por
  migración. La historia de git no se reescribe.
- `packages/server/dist/db/migrations/` y el build de Electron copian solo los
  archivos SQL y el journal.
- Pasar a Drizzle 1.0 más adelante requiere todos los snapshots históricos
  para `drizzle-kit up`. Los snapshots `0000`–`0116` salen del commit anterior
  a este cambio, y los posteriores de las versiones sucesivas de
  `latest_snapshot.json` en git.
