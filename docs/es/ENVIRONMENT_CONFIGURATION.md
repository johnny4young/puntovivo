# Configuración del entorno

**Idioma:** Español · [English](../ENVIRONMENT_CONFIGURATION.md)

## Descripción general

Puntovivo lee la configuración de dos lugares:

- `.env` en la raíz para el servidor y el entorno de escritorio.
- `apps/web/.env` para los ajustes web que Vite incorpora a la compilación.

Los ejemplos están en:

- [.env.example](../../.env.example)
- [apps/web/.env.example](../../apps/web/.env.example)

## Variables de entorno de la raíz

Estas variables afectan al servidor Fastify, al entorno de escritorio integrado o a ambos.

### Entorno del servidor

| Variable                           | Valor predeterminado                                                                                        | Propósito                                                                                                                                                                                                                                                                                                                                                                                                                         |
| ---------------------------------- | ----------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `PUNTOVIVO_AUTHORITY_MODE`         | `device_local`                                                                                              | Modo del nodo de autoridad según ADR-0008: `device_local`, `site_hub` o `hub_client`. Un valor inválido impide el inicio.                                                                                                                                                                                                                                                                                                         |
| `PUNTOVIVO_BIND_HOST`              | `127.0.0.1`                                                                                                 | Host de escucha del servidor Fastify integrado. Tiene prioridad sobre `HOST`.                                                                                                                                                                                                                                                                                                                                                     |
| `PUNTOVIVO_BIND_PORT`              | `8090`                                                                                                      | Puerto de escucha del servidor Fastify integrado. Tiene prioridad sobre `PORT`.                                                                                                                                                                                                                                                                                                                                                   |
| `PUNTOVIVO_HUB_URL`                | Sin definir                                                                                                 | URL obligatoria del hub cuando `PUNTOVIVO_AUTHORITY_MODE=hub_client`. El proceso principal de Electron conserva la autenticación renovable y solo reenvía solicitudes `/api/*` a este destino fijo. Los clientes empaquetados requieren HTTPS; en desarrollo se acepta HTTP únicamente para `localhost`, `127.0.0.1` o `::1`. Una URL ausente, inválida, con credenciales o una URL LAN insegura impide el inicio del escritorio. |
| `PUNTOVIVO_SITE_ID`                | Sin definir                                                                                                 | Identificador de sede proporcionado por el operador; si es null, se consulta la base de datos. En un `hub_client`, el hub empareja la terminal con esta sede solo cuando un administrador inicia sesión en ella o se envía un código de emparejamiento válido; después de cambiarlo, inicie sesión con un código de emparejamiento de la nueva sede.                                                                              |
| `PUNTOVIVO_DEVICE_ID`              | Sin definir                                                                                                 | Identificador de dispositivo proporcionado por el operador; si es null, se usa `device-id.txt`.                                                                                                                                                                                                                                                                                                                                   |
| `PUNTOVIVO_ALLOWED_LAN_ORIGINS`    | Sin definir                                                                                                 | Orígenes CORS separados por comas aceptados en modo `site_hub`. El servidor Store Hub requiere al menos un origen explícito para iniciar.                                                                                                                                                                                                                                                                                         |
| `PORT`                             | `8090`                                                                                                      | Alias anterior de `PUNTOVIVO_BIND_PORT`. Se respeta si la variable nueva no está definida para mantener compatibles los despliegues independientes existentes.                                                                                                                                                                                                                                                                    |
| `HOST`                             | `127.0.0.1`                                                                                                 | Alias anterior de `PUNTOVIVO_BIND_HOST`. Tiene la misma compatibilidad descrita para `PORT`.                                                                                                                                                                                                                                                                                                                                      |
| `DATABASE_URL`                     | Valor interno predeterminado                                                                                | Ruta de la base SQLite en modo independiente.                                                                                                                                                                                                                                                                                                                                                                                     |
| `PUNTOVIVO_DB_KEY`                 | Sin definir en desarrollo/pruebas; **obligatoria en los demás casos**                                       | Clave SQLCipher del servidor independiente: exactamente 64 caracteres hexadecimales, equivalentes a 32 bytes. En un entorno de producción, el inicio falla antes de abrir SQLite si falta la clave o tiene formato inválido. Guárdela en el administrador de secretos del despliegue; nunca la agregue al repositorio ni a logs. Genérela con `openssl rand -hex 32`.                                                             |
| `PUNTOVIVO_SQLITE_BUSY_TIMEOUT_MS` | `5000`                                                                                                      | Ajuste opcional del tiempo de espera por el bloqueo de escritura de SQLite. Úselo solo en pruebas o desarrollo con alta contención que compartan intencionalmente una base local.                                                                                                                                                                                                                                                 |
| `JWT_SECRET`                       | Se genera durante la ejecución en `device_local`; **se requiere un secreto fuerte explícito** en `site_hub` | Secreto para firmar JWT. Store Hub requiere un valor explícito de al menos 32 caracteres, con al menos 8 caracteres únicos y que no sea un marcador de ejemplo. Los secretos débiles o generados automáticamente pueden invalidar las sesiones de cajeros o debilitar los tokens LAN. Consulte [`ARCHITECTURE.md`](ARCHITECTURE.md#sincronización-y-nodo-de-autoridad).                                                           |
| `PUNTOVIVO_EXTERNAL_ORDER_KEY`     | Sin definir                                                                                                 | Clave opcional para proteger las credenciales de los conectores de pedidos externos: exactamente 64 caracteres hexadecimales. Si no se define, el servidor reutiliza su clave de cifrado existente.                                                                                                                                                                                                                               |
| `NODE_ENV`                         | Sin definir                                                                                                 | Marcador estándar de entorno de Node. Se lee junto con `PUNTOVIVO_RUNTIME_ENV`.                                                                                                                                                                                                                                                                                                                                                   |
| `PUNTOVIVO_RUNTIME_ENV`            | Lo establece el lanzador si ningún marcador está definido                                                   | Marcador de entorno: `development`, `test` o `production`. Determina si se permiten una base sin clave, las credenciales fijas de desarrollo y los mecanismos de prueba.                                                                                                                                                                                                                                                          |

El servidor independiente lee estas variables mediante el resolutor compartido de
[config/runtime.ts](../../packages/server/src/config/runtime.ts)
y los puntos de inicio en
[standalone-development.ts](../../packages/server/src/standalone-development.ts),
[standalone-production.ts](../../packages/server/src/standalone-production.ts),
[standalone.ts](../../packages/server/src/standalone.ts) y
[apps/desktop/src/main/index.ts](../../apps/desktop/src/main/index.ts).

### Registro de mensajes

| Variable                       | Valor predeterminado                             | Propósito                                                                                                                                       |
| ------------------------------ | ------------------------------------------------ | ----------------------------------------------------------------------------------------------------------------------------------------------- |
| `VERBOSE`                      | `false`                                          | `true` activa el registro detallado de cada solicitud. El servidor independiente también lo activa cuando `NODE_ENV=development`.               |
| `PUNTOVIVO_LOG_LEVEL`          | `info` en producción, `debug` en los demás casos | Nivel de registro: `trace`, `debug`, `info`, `warn`, `error` o `fatal`.                                                                         |
| `PUNTOVIVO_ALLOW_VERBOSE_PROD` | Sin definir                                      | Defínala en `1` para permitir el registro detallado cuando `NODE_ENV=production`. Sin ella, el servidor se niega a iniciar con esa combinación. |

### Límites de solicitudes

El límite global se aplica por IP a todas las rutas HTTP. Los límites por grupo
se aplican a las llamadas tRPC; los procedimientos `auth.*` conservan sus
propios límites fijos. Los valores deben ser enteros positivos; cualquier otro
valor conserva el predeterminado.

| Variable                                     | Valor predeterminado | Propósito                                                                                            |
| -------------------------------------------- | -------------------- | ---------------------------------------------------------------------------------------------------- |
| `PUNTOVIVO_GLOBAL_RATE_LIMIT_MAX`            | `100`                | Solicitudes por minuto por IP en todas las rutas.                                                    |
| `PUNTOVIVO_RATE_LIMIT_SALES_WRITE_MAX`       | `240`                | Mutaciones de ventas por ventana, por negocio, sede y usuario.                                       |
| `PUNTOVIVO_RATE_LIMIT_SALES_WRITE_WINDOW_MS` | `60000`              | Ventana del grupo de escritura de ventas, en milisegundos.                                           |
| `PUNTOVIVO_RATE_LIMIT_WRITE_MAX`             | `120`                | Otras mutaciones por ventana, por negocio y usuario.                                                 |
| `PUNTOVIVO_RATE_LIMIT_WRITE_WINDOW_MS`       | `60000`              | Ventana del grupo de escritura, en milisegundos.                                                     |
| `PUNTOVIVO_RATE_LIMIT_READ_MAX`              | `600`                | Consultas por ventana, por negocio y usuario.                                                        |
| `PUNTOVIVO_RATE_LIMIT_READ_WINDOW_MS`        | `60000`              | Ventana del grupo de lectura, en milisegundos.                                                       |
| `PUNTOVIVO_RATE_LIMIT_PUBLIC_MAX`            | `60`                 | Llamadas sin autenticación por ventana, por IP.                                                      |
| `PUNTOVIVO_RATE_LIMIT_PUBLIC_WINDOW_MS`      | `60000`              | Ventana del grupo público, en milisegundos.                                                          |
| `PUNTOVIVO_RATE_LIMIT_PUBLIC_API_MAX`        | `120`                | Llamadas a `publicApi.*` por ventana, por negocio e IP. Ningún procedimiento usa este grupo todavía. |
| `PUNTOVIVO_RATE_LIMIT_PUBLIC_API_WINDOW_MS`  | `60000`              | Ventana del grupo de la API pública, en milisegundos.                                                |

### Proveedores de IA

| Variable                                        | Valor predeterminado     | Propósito                                                                                                                                                                                                                                                                |
| ----------------------------------------------- | ------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `ANTHROPIC_API_KEY`                             | Sin definir              | Activa el proveedor Anthropic.                                                                                                                                                                                                                                           |
| `OPENAI_API_KEY`                                | Sin definir              | Activa el proveedor OpenAI.                                                                                                                                                                                                                                              |
| `OLLAMA_BASE_URL`                               | `http://localhost:11434` | URL base del servidor Ollama. Puntovivo solo permite modelos locales de Ollama (rechaza etiquetas `:cloud`/`-cloud`, alias remotos en `/api/tags` y modelos ausentes en `/api/tags`); considere definir `OLLAMA_NO_CLOUD=1` en el servicio de Ollama cuando corresponda. |
| `AWS_REGION`                                    | `us-east-1`              | Región con la que se calcula el precio del OCR de facturas con Textract. Si no está definida, se lee `AWS_DEFAULT_REGION`.                                                                                                                                               |
| `PUNTOVIVO_TEXTRACT_ANALYZE_EXPENSE_PRICES_USD` | Sin definir              | Mapa JSON de región de AWS a USD por página. El OCR de facturas con Textract se rechaza hasta que la región actual tenga un precio positivo.                                                                                                                             |

### Telemetría

| Variable                              | Valor predeterminado | Propósito                                                                                                            |
| ------------------------------------- | -------------------- | -------------------------------------------------------------------------------------------------------------------- |
| `PUNTOVIVO_SENTRY_DSN`                | Sin definir          | DSN de Sentry o GlitchTip para los reportes de errores del servidor y del escritorio. Sin definir, no se envía nada. |
| `PUNTOVIVO_SENTRY_TRACES_SAMPLE_RATE` | `0`                  | Fracción de spans del servidor que se envía, de `0` a `1`. Un valor inválido vuelve a `0`.                           |

La compilación web tiene sus propias variables de telemetría, listadas en
Variables de entorno web. Consulte [Observabilidad](./OBSERVABILITY.md#configuración).

### Entorno de escritorio / Electron

| Variable                             | Valor predeterminado    | Propósito                                                                                                                                                                                                  |
| ------------------------------------ | ----------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `WEB_DEV_SERVER_URL`                 | `http://localhost:3000` | URL del renderer durante el desarrollo de escritorio. Debe ser un host loopback (`localhost`, `127.0.0.1` o `[::1]`); desde cualquier otro host la ventana carga, pero se rechazan todas las llamadas IPC. |
| `PUNTOVIVO_OPEN_DEVTOOLS`            | Sin definir             | `true` abre DevTools al iniciar. Se ignora en las versiones empaquetadas.                                                                                                                                  |
| `PUNTOVIVO_SERVER_WORKER_MAX_OLD_MB` | `384`                   | Límite del heap de generación antigua, en MB, para el worker del servidor integrado.                                                                                                                       |

### Actualizaciones

| Variable                        | Valor predeterminado                         | Propósito                                                                                                                              |
| ------------------------------- | -------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------- |
| `AUTO_UPDATE`                   | Activado, salvo que se establezca en `false` | Activa el actualizador del escritorio.                                                                                                 |
| `PUNTOVIVO_UPDATE_REPO_PRIVATE` | Sin definir                                  | `true` deja el actualizador en modo de solo aviso: informa que hay un release nuevo y el usuario lo descarga manualmente.              |
| `PUNTOVIVO_UPDATE_TOKEN`        | Sin definir                                  | Token opcional de GitHub, de solo lectura, para la consulta de releases en modo de solo aviso. Si no está definido, se lee `GH_TOKEN`. |

El porcentaje de despliegue gradual y la versión mínima son controles del
release, no variables de entorno. Consulte
[Cadena de actualización](./SECURITY.md#cadena-de-actualización).

### Recuperación

| Variable                       | Valor predeterminado | Propósito                                                                                                                                                 |
| ------------------------------ | -------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `PUNTOVIVO_EMERGENCY_RECOVERY` | Sin definir          | Debe ser `1` para que el comando de recuperación de emergencia emita un código. Consulte [Contraseñas olvidadas](./LOGIN_GUIDE.md#contraseñas-olvidadas). |

### Desarrollo y pruebas de extremo a extremo

| Variable                               | Valor predeterminado     | Propósito                                                                                                                                                                                                                       |
| -------------------------------------- | ------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `PUNTOVIVO_DEV_ADMIN_PASSWORD`         | Valor fijo de desarrollo | Contraseña del administrador que se crea en una base nueva de desarrollo o de pruebas. Se lee una sola vez, al crear los datos iniciales. Consulte [DEV-SEED.md](./DEV-SEED.md#cuentas-de-prueba-y-aislamiento-entre-negocios). |
| `PUNTOVIVO_E2E`                        | Sin definir              | Las suites de Playwright la definen en `1` para activar mecanismos exclusivos de prueba. Las builds de escritorio publicadas la ignoran.                                                                                        |
| `PUNTOVIVO_E2E_BUILD`                  | `0`                      | Solo de compilación: `scripts/build-electron-main.mjs --e2e` la define para incluir los mecanismos de prueba y soak. Las demás builds fuerzan `0`.                                                                              |
| `PUNTOVIVO_E2E_UPDATER`                | Sin definir              | Con `PUNTOVIVO_E2E=1` en una build de prueba E2E, el valor `1` permite que la suite de escritorio simule una actualización descargada.                                                                                          |
| `PUNTOVIVO_E2E_API_ORIGIN`             | `http://localhost:8090`  | Origen de la API que usa la suite web de Playwright.                                                                                                                                                                            |
| `PUNTOVIVO_SUPPRESS_CREDENTIAL_BANNER` | Sin definir              | `true` oculta el aviso de credenciales del primer inicio en la salida capturada de las pruebas.                                                                                                                                 |

Las entradas `SEED_PRESET`, `SEED_RESET`, `SEED_COUNTRY` y `SEED_TARGET` del
comando de datos iniciales se describen en [DEV-SEED.md](./DEV-SEED.md). Los
scripts de soak y de ensayo de recuperación definen sus propias variables
`PUNTOVIVO_SOAK*` y `REHEARSAL_*`; no las defina manualmente.

## Variables de entorno web

Vite incorpora estas variables a la compilación y deben usar el prefijo `VITE_*`.

| Variable                            | Valor predeterminado                   | Propósito                                                                                                                   |
| ----------------------------------- | -------------------------------------- | --------------------------------------------------------------------------------------------------------------------------- |
| `VITE_API_URL`                      | `http://localhost:8090`                | URL base del servidor utilizada por el cliente tRPC.                                                                        |
| `VITE_WEB_VITALS_SAMPLE_RATE`       | `0.1` en producción, `1` en desarrollo | Fracción de cargas de página que reportan Web Vitals, de `0` a `1`.                                                         |
| `VITE_TASK_MEASUREMENT_SAMPLE_RATE` | `0.1` en producción, `1` en desarrollo | Fracción de intentos de tarea que se miden, de `0` a `1`.                                                                   |
| `VITE_PUNTOVIVO_SENTRY_DSN`         | Sin definir                            | DSN de Sentry o GlitchTip para los reportes de errores del renderer. Sin definir, la compilación no incluye código del SDK. |

Archivo relacionado:
[trpc.ts](../../apps/web/src/lib/trpc.ts)

## Configuraciones habituales

### Desarrollo local de escritorio

```bash
pnpm install --frozen-lockfile
pnpm --filter @puntovivo/desktop run native:ensure:electron
pnpm run dev:desktop
```

Si la verificación nativa falla, consulte
[Solución de problemas](./TROUBLESHOOTING.md#1-un-módulo-nativo-no-carga).

### Web local con servidor independiente

```bash
pnpm run dev:web-stack
```

### Puerto personalizado del backend

```bash
# root .env
PORT=9000

# apps/web/.env
VITE_API_URL=http://localhost:9000
```

## Comportamientos importantes

### Las variables de Vite se resuelven al compilar

Cambiar `apps/web/.env` requiere reiniciar el servidor de desarrollo web o
volver a compilar el bundle web.

### Las variables del servidor se resuelven durante la ejecución

Cambiar las variables de la raíz o del servidor solo requiere reiniciar el
proceso correspondiente.

### El cifrado de la base independiente rechaza configuraciones inseguras

El proceso independiente permite una base en archivo sin clave únicamente si
todos los marcadores de entorno declarados (`NODE_ENV`, `PUNTOVIVO_RUNTIME_ENV`) son explícitamente `development`
o `test`. Un entorno sin definir se trata como producción y se rechaza si no
hay clave. El comando `dev` del paquete establece desarrollo si el entorno no
estaba definido; `start` establece producción. Ninguno de los lanzadores
reemplaza un marcador proporcionado por el operador. Cualquier otro valor,
incluidos `production`, `staging`, uno desconocido o un conflicto donde algún
marcador indique producción, requiere un `PUNTOVIVO_DB_KEY` válido.

Si falta la clave, el proceso termina antes de abrir SQLite con este mensaje:

```text
PUNTOVIVO_DB_KEY is required for standalone startup outside development/test. Set a 64-character hexadecimal SQLCipher key; refusing to create or open a cleartext production database.
```

Las claves con formato inválido también se rechazan antes de conectar a la base.
El entorno no genera, reduce la protección ni reemplaza silenciosamente una
clave de producción. Guárdela en el administrador de secretos del despliegue y
respáldela por separado de la base cifrada. Establecer una clave no convierte
silenciosamente una base independiente existente en texto plano. No hay
conversión automática para el servidor independiente: realice y ensaye una
migración sin conexión sobre una copia verificada antes de pasar el despliegue
a producción.

### El servidor independiente usa el Node.js del equipo

Al iniciar, el servidor independiente compara el Node.js instalado con
`engines.node` de `packages/server/package.json`. Si la versión no cumple, el
servidor registra una advertencia y sigue funcionando. Actualice Node.js y
reinicie el servidor. La aplicación de escritorio no se ve afectada: usa el
entorno propio de Electron.

### El modo de escritorio mantiene Fastify integrado

En escritorio, el backend se ejecuta en un worker thread dentro del proceso de
Electron; no se inicia un proceso de servidor aparte.
El bundle web sigue necesitando el `VITE_API_URL` correcto durante el desarrollo
y la compilación del renderer.

## Verificación

```bash
curl http://localhost:8090/api/health
curl http://localhost:8090/api/trpc/health.check
```

Si cambió los puertos, ajuste la URL.
