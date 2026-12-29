# Guía de usuario

## Antes de empezar

Necesitas:
1. Una cuenta de **AllDebrid** y su clave de API (alldebrid.com/apikeys).
2. Una cuenta de **Usenet que permita publicar** (subir). Muchas cuentas sólo
   permiten descargar: consúltalo con tu proveedor.
3. Un **grupo de noticias** en el que estés autorizado a publicar. Por defecto
   se propone `alt.binaries.flowed`; `alt.binaries.test` es sólo para pruebas.
4. Contenido que tengas derecho a descargar y redistribuir.

No necesitas un indexador: es opcional.

## Asistente inicial (aplicación de escritorio)

1. **AllDebrid**: pega la clave y pulsa «Comprobar conexión».
2. **Usenet**: servidor, puerto (563 con TLS), usuario, contraseña, grupo y
   conexiones. La comprobación indica si el servidor permite publicar.
3. **Modo**: independiente o colaborar con un coordinador.
4. **Límites**: descarga y subida máximas (0 = sin límite).
5. **Resumen**.

Las claves se guardan en el llavero del sistema (Llavero de macOS,
Administrador de credenciales de Windows, Secret Service en Linux).

## Transferir

En «Transferencias», pega un enlace o magnet y pulsa «Transferir». Puedes
pausar, reanudar o cancelar. Si cierras la aplicación o se corta la conexión,
la transferencia continúa donde se quedó sin volver a publicar lo ya publicado.

**Nombres ocultos**: todo se publica siempre con identificadores aleatorios
(no hay opción para publicar con el nombre original). Se genera un
**manifiesto privado** junto al NZB con los nombres originales y su SHA-256.
Tras descargar con cualquier cliente NZB, `reborn restore manifiesto.json carpeta`
renombra los archivos verificando su integridad. No compartas el manifiesto.

Con nombres aleatorios se conserva la extensión (`.mkv`, `.part1.rar`…) para
que los clientes y los extractores funcionen. Si usas **NZBGet** y el trabajo
tiene varios archivos del mismo tipo, desactiva su opción `RenameAfterUnpack`
antes de descargar (ver [compatibilidad](compatibility.md)).

## Velocidades y unidades

- `KB/s` y `MB/s` son **bytes** por segundo (1 MB = 1 000 000 bytes).
- `Mbps` son **bits** por segundo: 100 Mbps = 12,5 MB/s.
- Los límites son globales para todo el equipo y se aplican al instante.

## Descansos, cuotas y horarios

Todos opcionales: descanso tras cada trabajo, tras X GB o tras X minutos de
actividad; cuotas diarias de descarga/subida/actividad; horario y días
permitidos (en tu zona horaria, con cambios de hora incluidos). Cuando se
alcanza un límite, la transferencia se pausa y continúa sola después.

En la app (y en `reborn web`), Ajustes → «Horario y límites» permite elegir
franjas horarias y días, un máximo de subida al día (sigue sola a medianoche) y
un tope total («Parar al subir en total»): al llegar se para hasta que pulses
«Reiniciar contador» o «Reiniciar y seguir» en el Inicio.

Son preferencias tuyas: **no garantizan** que un proveedor no restrinja tu cuenta.

## Colaborar con un coordinador

En «Colaborar» introduce la dirección (https), el token que te dé el
administrador y un nombre para tu equipo, y acepta el consentimiento. El
coordinador te envía enlaces; nunca recibe tus claves ni puede acceder a tus
archivos, y sus límites recomendados sólo pueden reducir los tuyos. Puedes
dejar de colaborar en cualquier momento.

**Tu apodo** (Ajustes → Colaborador, o en el asistente): el nombre con el que
te ven los demás colaboradores, por ejemplo tu usuario de Telegram sin la `@`.
Puedes inventarte uno o dejarlo vacío para salir como «Anónimo». Si usas el
mismo apodo en varios equipos, cuentas como una sola persona. En la CLI:
`reborn coordinator nick tu_apodo` (`--clear` para quitarlo).

**Copiar también a 1Fichier** (Ajustes → Colaboración, apagado al empezar):
tu equipo copia a 1Fichier archivos que ya están en Usenet, si el coordinador se
lo pide. Si lo enciendes, funciona aunque no tengas cuenta de subida a Usenet,
o la hayas desactivado: basta con una de descarga. Usa tu cuenta de descarga y tu conexión, y
cuenta para tus límites, tu horario y tus cuotas. No necesitas cuenta de
1Fichier, pero 1Fichier ve tu IP. No se copia nada si usas un proxy o si solo
aceptas trabajos de AllDebrid.

**Si el coordinador cambia de dirección** (Ajustes → Colaboración → «Cambiar
dirección»): escribe la nueva y guarda. Sigues con tu token, tu apodo y tu
historial; si una subida está en marcha, continúa. Si la dirección no acepta tu
token (no es tu coordinador), no se cambia nada.

Mientras colaboras, el **Inicio** muestra además lo que comparte el
coordinador (si su administrador no lo ha desactivado): la velocidad de subida
de todos juntos, lo subido en total, el progreso del catálogo y las últimas
subidas, quién está conectado y qué sube, y el ranking por gigas subidos. Se
actualiza cada 15 segundos mientras el Inicio está abierto. Lo que subes desde
**Subir** cuenta igual que los trabajos de «Colaborar»: los demás ven el título y
tu velocidad mientras se sube, y suma a tu ranking al publicarse.

## Subir desde Telegram

En **Subir → Telegram** puedes buscar en todos tus chats, grupos y canales
y subir los archivos que elijas. Se leen de Telegram mientras se suben: no
se guardan en tu equipo.

1. Crea tu propia aplicación de Telegram en
   [my.telegram.org](https://my.telegram.org/apps) (inicia sesión con tu
   número → «API development tools»). Copia el `api_id` y el `api_hash`.
2. En **Ajustes → Telegram**, pégalos y pulsa **Guardar**.
3. Pulsa **Vincular cuenta**: con **Código QR**, escanéalo desde Telegram en
   el móvil (Ajustes → Dispositivos → Vincular dispositivo). Con
   **Teléfono**, escribe tu número con prefijo y el código que te llega. Si
   tienes verificación en dos pasos, se pide tu contraseña.
4. En **Subir**, pulsa **Telegram**, busca por título o nombre de archivo,
   marca lo que quieras y pulsa **Añadir**. Las partes `.001`, `.002`… o
   `.part01.rar`… del mismo chat se unen solas; los 7z no se admiten.

La sesión se guarda en el llavero del sistema. En un servidor sin llavero
se guarda en `telegram.session`, dentro de la carpeta de datos y solo
legible por tu usuario. También puedes darla con `REBORN_TELEGRAM_API_FILE`
(contenido `api_id:api_hash`) y `REBORN_TELEGRAM_SESSION_FILE`.
**Desvincular** cierra la sesión también en Telegram (desaparece de
«Dispositivos»). No uses la misma sesión en dos equipos a la vez: Telegram
puede cerrarla.

## Recuperar un archivo

`reborn download archivo.nzb --out carpeta` descarga, verifica cada parte
(CRC32) y muestra el SHA-256 final.

## Solución de problemas

| Mensaje | Qué hacer |
|---|---|
| `AUTH_BAD_APIKEY` | Revisa o regenera la clave de AllDebrid |
| `AUTH_BLOCKED` | Confirma la nueva ubicación desde el correo de AllDebrid |
| `NO_SERVER` | AllDebrid no permite usarse desde servidores/VPN |
| «posting not permitted» | Tu cuenta Usenet no permite publicar |
| «source content changed» | El archivo cambió en origen; la transferencia se reinicia de forma controlada |
