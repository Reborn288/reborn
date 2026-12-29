# Instalar un worker con Docker

Guía para colaborar con un coordinador de reborn desde un servidor, un NAS o
cualquier equipo con Docker. Se tarda unos 10 minutos.

## Qué necesitas

- **Docker** con el plugin `compose`. Linux o macOS; en Windows, usa una
  terminal de WSL. Comprueba que funciona con `docker compose version`.
- **La dirección del coordinador** y un **token de alta de un solo uso**. Te
  los da el administrador; el token sirve para un único equipo.
- **Tu cuenta Usenet con permiso de publicación**: servidor, usuario,
  contraseña y conexiones que permite.
- **Tu clave de API de AllDebrid.**

El coordinador nunca recibe tus claves: se quedan en tu equipo.

## 1. Preparar la carpeta

```sh
mkdir reborn-worker && cd reborn-worker
curl -fsSLo compose.yaml https://raw.githubusercontent.com/Reborn288/reborn/main/deploy/compose.worker.yaml
mkdir -m 700 secrets
```

## 2. Guardar las claves

Cada comando pide el valor sin mostrarlo y lo guarda en `secrets/`, sin que
quede en el historial de la terminal. **Pega las líneas de una en una**: si las
pegas todas de golpe, puede guardarse como clave el texto de la línea
siguiente. Tras cada una, escribe o pega el valor (no se ve nada, es normal) y
pulsa Intro.

```sh
printf 'Contraseña Usenet: ';   IFS= read -rs v && printf '%s' "$v" > secrets/usenet;    unset v; echo
```

```sh
printf 'Clave de AllDebrid: ';  IFS= read -rs v && printf '%s' "$v" > secrets/alldebrid; unset v; echo
```

```sh
chmod 644 secrets/*
```

El contenedor no se ejecuta como root, así que los archivos deben poder
leerse; la carpeta `secrets` (permisos `700`) impide que otros usuarios del
equipo lleguen a ellos.

## 3. Configurar Usenet y comprobar

Cambia el servidor, el usuario y, si hace falta, el grupo y las conexiones:

```sh
docker compose run --rm worker setup usenet --host news.example.com --user TU_USUARIO --connections 8
docker compose run --rm worker check
```

`check` comprueba AllDebrid y Usenet **sin publicar nada**. Las dos líneas
deben salir con ✓ antes de seguir. Las opciones de puerto, grupo y límite de
conexiones de `setup usenet` están en la
[guía de la CLI](cli-guide.md#2-configuración-inicial).

## 4. Darte de alta en el coordinador

```sh
docker compose run --rm worker coordinator join https://COORDINADOR --name nombre-de-tu-equipo
```

Te explica qué implica colaborar, te pide que lo aceptes (`y`) y luego el token
de alta (`enr_…`), que no se muestra al pegarlo. No lo pongas en
`REBORN_COORDINATOR_TOKEN`: esa variable es para el token definitivo del worker
(`wkr_…`), que se crea en este paso. El token del worker se guarda en el
volumen de Docker (`/data/coordinator.token`).

Al terminar verás este mensaje. **Es normal y no tienes que hacer nada**:

> Sin llavero: credencial guardada en /data/coordinator.token. Arranca el
> worker con REBORN_COORDINATOR_TOKEN_FILE=/data/coordinator.token

El «llavero» es el almacén de contraseñas de un ordenador con escritorio, que
dentro de Docker no existe. La variable que pide ya viene puesta en
`compose.yaml`.

Opcionalmente, elige el apodo
con el que apareces:

```sh
docker compose run --rm worker coordinator nick tu_apodo
```

## 5. Arrancarlo

```sh
docker compose up -d
docker compose logs -f
```

Sal de los logs con Ctrl-C; el worker sigue funcionando y vuelve a arrancar
solo si se reinicia el equipo.

## Interfaz web (opcional)

Si prefieres ver y controlar el worker desde el navegador (transferencias,
pausar, límites, horarios…), puedes arrancarlo en modo web. Hace el mismo
trabajo que el worker y además sirve la interfaz, así que lo **sustituye**:
no hace falta arrancar los dos.

Haz antes los pasos 1 a 4. Luego, en la misma carpeta, descarga el archivo de
la web:

```sh
curl -fsSLo compose.web.yaml https://raw.githubusercontent.com/Reborn288/reborn/main/deploy/compose.worker-web.yaml
```

Elige la contraseña para entrar. **Pega esta línea sola**, escribe la
contraseña (no se ve nada, es normal) y pulsa Intro:

```sh
printf 'Contraseña para la web: '; IFS= read -rs v && printf '%s' "$v" > secrets/web-password; unset v; echo
```

Y arráncalo:

```sh
chmod 644 secrets/web-password
echo 'COMPOSE_FILE=compose.yaml:compose.web.yaml' >> .env
docker compose up -d
```

La línea de `.env` hace que todos los comandos `docker compose` de esta
carpeta usen también `compose.web.yaml`, así que el resto de la guía sirve
igual. Abre **http://localhost:8484** y entra con esa contraseña.

**Desde otro equipo** (por ejemplo, si el worker está en un NAS o un
servidor): la web sólo escucha en ese equipo, por seguridad. Desde tu
portátil, abre un túnel SSH y deja esa terminal abierta mientras la usas:

```sh
ssh -L 8484:localhost:8484 usuario@ip-del-servidor
```

y abre **http://localhost:8484** en el portátil. Si el puerto 8484 ya está
ocupado, añade `REBORN_WEB_PORT=8585` (u otro) al `.env`, vuelve a hacer
`docker compose up -d` y usa ese número en la URL y en el túnel. Para
publicarla en internet con HTTPS hace falta un proxy inverso; consulta
[Despliegue](deployment.md#interfaz-web-opcional-del-worker).

El asistente de la web no puede guardar claves dentro de Docker: muestra la
variable de la que lee cada una (por ejemplo `REBORN_USENET_DESTINO_PASSWORD_FILE`)
y las toma de los archivos de `secrets/`. Si cambias uno, pulsa «Volver a
comprobar». El alta en el coordinador se sigue haciendo con el paso 4.

Para volver al modo sin web, borra la línea `COMPOSE_FILE` de `.env` y haz
`docker compose up -d`.

**TMDB y TheTVDB** (para que «Subir» identifique películas y series): crea
el archivo con la clave y quita el `#` de las líneas de `tmdb` (y `tvdb`, si
la tienes) en `compose.web.yaml`. Pega la primera línea sola, escribe la clave
y pulsa Intro antes de seguir con las otras dos:

```sh
printf 'Clave de TMDB: '; IFS= read -rs v && printf '%s' "$v" > secrets/tmdb; unset v; echo
```

```sh
chmod 644 secrets/tmdb
docker compose up -d --force-recreate
```

En Ajustes, la sección de claves dice si las ha leído.

**Peticiones**: la web tiene también la pestaña Peticiones, igual que la app
de escritorio. La pestaña para renombrar archivos sigue solo en la app.

**Subir desde la web**: la pestaña Subir puede leer archivos de tu ordenador
a través del navegador (no se copian al servidor) o de la carpeta `subir/`
de esta carpeta, que el contenedor ve, solo para leer, como `/data/subir`.
Para que el servidor suba con tu equipo apagado, copia antes ahí los
archivos, por ejemplo con `rsync -P archivo.mkv usuario@ip-del-servidor:ruta/subir/`.
También puede subir desde **Addons** de Stremio, que quedan guardados en el
volumen de datos del worker.
Más detalles en la [guía de la CLI](cli-guide.md#subir-desde-la-interfaz-web).

## Mantenimiento

| Para | Comando |
|---|---|
| Ver si está en marcha | `docker compose ps` |
| Ver los logs | `docker compose logs -f` |
| Estado y configuración | `docker compose run --rm worker status` |
| Actualizar a la última imagen | `docker compose pull && docker compose up -d` |
| Pararlo | `docker compose down` |
| Cambiar una clave | edita el archivo de `secrets/` y `docker compose up -d --force-recreate` |
| Dejar de colaborar | `docker compose down`, luego `docker compose run --rm worker coordinator leave` |
| Borrarlo todo | lo anterior y `docker volume rm reborn-worker` |

Límites, descansos y horarios se configuran igual que en la CLI, con
`docker compose run --rm worker …` delante del comando; consulta la
[guía de la CLI](cli-guide.md#6-límites-descansos-y-horarios).

Por defecto se usa la etiqueta `latest`, la última versión publicada. Para
fijar una, crea junto a `compose.yaml` un archivo `.env` con
`REBORN_TAG=X.Y.Z` (el número de la versión que quieras).

## Si lo instalaste antes del 27 de diciembre

La imagen ha cambiado de sitio: `reborndocker/reborn-worker` ya no es nuestra y
no se debe usar. En la carpeta donde está tu `compose.yaml`:

```sh
sed -i.bak 's#reborndocker/#nosoymaniac/#; s#:-edge}#:-latest}#' compose.yaml
docker compose pull && docker compose up -d
```

Tu configuración y tu alta se conservan. Si tienes un `.env` con
`REBORN_TAG=edge`, cambia `edge` por `latest`.

## Problemas frecuentes

| Mensaje | Qué hacer |
|---|---|
| `not joined to a coordinator` (y el contenedor se reinicia) | Falta el paso 4. Haz `docker compose down`, el alta y vuelve a arrancar |
| `AUTH_BAD_APIKEY` | La clave de `secrets/alldebrid` no es válida: corrígela |
| `Usenet: ✗ not configured` | Repite el paso 3; `setup usenet` debe terminar sin error |
| `REBORN_COORDINATOR_TOKEN_FILE: No such file or directory` al darte de alta | Versión 0.1.57 o anterior. Haz el alta con `docker run --rm -it -v reborn-worker:/data nosoymaniac/reborn-worker:latest coordinator join https://COORDINADOR --name nombre-de-tu-equipo` y sigue en el paso 5 |
| `coordinator rejected the credentials` al darte de alta | Si pusiste el token `enr_…` en `REBORN_COORDINATOR_TOKEN`, quítalo de ahí y repite el paso 4: te lo pedirá él |
| La web no acepta la contraseña | Vuelve a guardarla pegando la línea sola y haz `docker compose up -d --force-recreate`: solo se lee al arrancar |
| `permission denied` al leer `/run/secrets/…` | Ejecuta `chmod 644 secrets/*` |
| `network error` en `setup usenet` | Revisa el servidor y el puerto (563 con TLS por defecto) |
| `invalid Host or Origin` en la web | Entra por `http://localhost:PUERTO` (con el túnel SSH si es otro equipo), no por la IP ni por otro nombre |

Para la interfaz web opcional del worker y otras formas de desplegarlo, consulta
[Despliegue](deployment.md#worker-sin-escritorio-nasservidor).
