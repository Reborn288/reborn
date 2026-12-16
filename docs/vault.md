# Bóveda cifrada de Reborn

**Estado:** propuesta de diseño. Implementación, pruebas y piloto pendientes.

## Alcance e hipótesis

La bóveda creará una copia cifrada adicional del contenido que hoy reside en
Usenet, estimado en **1 PB decimal**. Los workers descargarán los originales
desde Newshosting y publicarán los lotes cifrados en ViperNews con una cuenta
dedicada. Newshosting será también el destino de verificación y lectura durante
la restauración. Se guardarán el catálogo, los NZB y el material de recuperación
fuera de Usenet. Los datos irremplazables tendrán prioridad y, si deben sobrevivir
a una pérdida general de Usenet, necesitarán una copia en un destino independiente.

| Magnitud | Estimación inicial |
| --- | ---: |
| Descarga del origen | ~1 PB |
| Subida con el 10–15 % de paridad | 1,10–1,15 PB |
| Artículos de unos 700 kB, incluida la paridad | ~1.570–1.640 millones |
| Subida a 1 Gbps efectivo sostenido | 102–106 días |
| Subida a 250 Mbps efectivos sostenidos | 13–14 meses |
| Restauración completa a 1 Gbps efectivo sostenido | ~93 días |

Las estimaciones suponen descarga y subida en paralelo y excluyen la expansión
de yEnc, el relleno, los metadatos, las verificaciones y los reintentos. El
caudal efectivo y la propagación entre ambos proveedores se medirán en el
piloto. Newshosting limita cada cuenta a una IP simultánea. Si hay workers en
varias sedes, habrá que dimensionar una salida común o cuentas adecuadas.
Confirmar con ViperNews el volumen previsto, el ritmo sostenible y los grupos
admitidos antes de escalar.
[FAQ de ViperNews](https://www.vipernews.com/faq/) ·
[Acceso desde varios dispositivos en Newshosting](https://support.newshosting.com/kb/article/107-can-i-log-in-from-multiple-computers-at-the-same-time/?section_id=173)

## Coordinador y workers

El coordinador asignará lotes a workers de confianza con capacidad de bóveda
anunciada y llevará el estado de cada lote. Los colaboradores podrán ofrecer
capacidad de backup desde la herramienta. El worker descargará los artículos
del NZB, comprobará sus segmentos y contrastará el hash del fichero cuando exista
una referencia fiable. Los originales incompletos o corruptos quedarán marcados
para revisión o reintento. El worker cifrará el flujo, generará PAR2 y publicará
el lote. Solo se incorporarán al manifiesto los lotes cuya disponibilidad haya
sido comprobada en Newshosting. La generación se dará por confirmada cuando
se publique el manifiesto raíz y el kit de recuperación pueda localizar una
copia externa completa y verificada. La copia anterior seguirá disponible
durante la actualización.

Usar las concesiones de trabajo del coordinador para autorizar transiciones de
estado y evitar que un worker con una concesión caducada confirme un lote.
Persistir el inventario de IDs y el material cifrado necesario para reanudar una
publicación interrumpida. Si un reemplazo puede servir los mismos bytes, conserva
los IDs. Si necesita regenerarlos, asigna una generación nueva con claves e IDs
nuevos. El coordinador debe poder recuperarse de una caída entre publicación y
confirmación, y seguir admitiendo workers sin soporte para la bóveda.

## Pestaña Backup Usenet

Añadir una pestaña **Backup Usenet** en la herramienta de subida. Reutilizar el
flujo de la subida colaborativa para el reparto de trabajos, la cola, el estado
de los workers y las métricas de grupo.

- Mostrar el estado general, los bytes de origen cubiertos por lotes
  confirmados en Newshosting frente al total previsto y los lotes pendientes,
  activos, en espera de propagación, verificados o con errores.
- Mostrar el caudal agregado de descarga y de subida por separado, los workers
  activos y la fase de cada trabajo. Calcular el caudal de grupo con informes
  recientes de los workers y contar cada lote una sola vez en el progreso de
  la copia, aunque se reintente.
- El propietario podrá iniciar y pausar la cola de backup. Cada colaborador
  podrá consultar y pausar su aportación. La vista operativa usa identificadores,
  fases, métricas y errores redactados. El índice con rutas y hashes de los
  ficheros se abre desde el entorno de restauración del propietario.

## Claves y material de recuperación

- Generar el par de claves de la bóveda en el entorno de recuperación del
  propietario. La **clave privada** quedará bajo su custodia. La herramienta
  de subida, los workers y el coordinador recibirán únicamente la **clave
  pública** de la bóveda. Verificar su huella al configurar cada worker para
  impedir que un cambio en el servidor sustituya el destinatario. Autorizar
  expresamente cualquier rotación de clave y conservar las claves privadas
  que correspondan a volúmenes aún vigentes.
- Cada worker generará una clave simétrica aleatoria por volumen y generación,
  derivará con HKDF subclaves para datos, paridad y páginas del índice, y
  protegerá la clave del volumen para la clave pública del propietario
  mediante HPKE. El worker manejará la clave temporal en memoria y la
  descartará tras sellar el volumen. Para reanudar, conservará los bytes
  cifrados y el sobre de la clave. Los workers ven en claro los originales
  de sus tareas durante el procesado. Si el requisito es que tampoco vean
  esos originales ni manejen claves temporales, el cifrado tendrá que
  ejecutarse en un equipo controlado por el propietario.
- Para permitir la reparación automática, el worker protegerá también la
  subclave de paridad con un segundo sobre HPKE, dirigido a un servicio de
  reparación con su propio par de claves. Vincular el sobre con la identidad
  y generación del conjunto. Ese sobre solo permite abrir la paridad y los
  metadatos PAR2 del conjunto. La clave del volumen sigue en el sobre del
  propietario, que permite recuperar también la paridad desde el kit aunque
  el servicio de reparación ya no esté disponible.
- Argon2id protegerá la clave privada en el kit a partir de una frase de al
  menos ocho palabras elegidas al azar y, si se configura, un fichero de
  clave. Usar una sal aleatoria de 128 bits. Elegir memoria, pases y
  paralelismo según el hardware previsto para recuperar y guardar dichos
  parámetros con la versión del formato. Para cambiar la frase o el coste
  de Argon2id, volver a proteger la clave privada. Usar
  `reborn_core::Secret` y `reborn_core::redact` para evitar que las claves
  temporales o credenciales lleguen a logs o diagnósticos.
- El kit incluirá el ID de bóveda, versión del formato, sal, parámetros de
  Argon2id, clave privada protegida e instrucciones y ubicación para recuperar el
  último manifiesto confirmado. Si se usa fichero de clave, incluir su copia en
  el plan de custodia. Guardar la frase en dos sitios físicos separados. La
  custodia 2 de 3 con Shamir es opcional y debe probarse si se adopta. La
  restauración depende de conservar todo el material requerido.

[RFC 9106 sobre Argon2id](https://www.rfc-editor.org/rfc/rfc9106.html) ·
[RFC 9180 sobre HPKE](https://www.rfc-editor.org/rfc/rfc9180.html)

## Formato y publicación

- Concatenar los ficheros en volúmenes inmutables de unos 1 GiB para la carga
  inicial. Para incrementales, evaluar 64 y 256 MiB y cerrar el lote cuando se
  llene o venza el plazo máximo de espera. Cada fichero podrá ocupar varios
  intervalos. Mantener un tamaño uniforme de cuerpo binario por artículo, de
  unos 700 kB, con relleno en el último artículo cuando haga falta. El tamaño
  transmitido puede variar por el escapado de yEnc y las cabeceras.
- Cifrar los datos con XChaCha20-Poly1305 en trozos autenticados de hasta
  64 KiB con la subclave de datos del volumen. Usar un contador único por
  trozo bajo esa clave. Incluir en los datos autenticados adicionales la
  versión del formato, la identidad y generación del volumen, la posición y
  la longitud del trozo. Empaquetar trozos completos en los artículos para
  leer solo los que cubran el fichero solicitado cuando los datos estén íntegros.
- Generar PAR2 sobre los bloques cifrados con un 10–15 % inicial de redundancia.
  Encapsular un slice de datos por artículo y cifrar y autenticar cada bloque de
  recuperación por separado. Elegir un tamaño de slice que permita encajar el
  bloque de recuperación con su cabecera y etiqueta en un solo artículo.
  Completar los cuerpos binarios con relleno de transporte reproducible
  fuera de los slices, de modo que se pueda reconstruir el cuerpo byte a
  byte a partir del slice recuperado y su posición. La pérdida de un artículo
  debe costar como máximo un slice de datos o de recuperación. Los metadatos
  PAR2 usarán identificadores opacos para los volúmenes cifrados. Replicarlos
  o protegerlos para evitar que dependan de un solo artículo. Recuperar un
  artículo perdido puede requerir otros artículos del mismo conjunto.
- Asignar IDs opacos con aleatoriedad criptográfica y guardar en el inventario
  la correspondencia con el tipo de artículo, generación, volumen y posición.
  Usar un dominio válido común de la aplicación para los `Message-ID`.
  Mantener nombres y asuntos opacos y aplicar límites de envío a los grupos
  acordados. El cifrado protege el contenido y el índice. Los proveedores
  siguen viendo metadatos de publicación, tiempos
  y volúmenes de tráfico. Comprobar en el piloto que el ID publicado permite
  localizar y autenticar el cuerpo en Newshosting.

[Especificación PAR2](https://parchive.github.io/doc/Parity%20Volume%20Set%20Specification%20v2.0.html) ·
[RFC 5536 sobre el formato de Netnews](https://www.rfc-editor.org/rfc/rfc5536.html)

## Índice, verificación y reparación

El manifiesto será versionado y paginado. Cada worker entregará páginas
comprimidas y cifradas para el propietario con las rutas, tamaños, hashes e
intervalos de su lote. El coordinador gestionará un inventario operativo con
IDs de artículos, tamaños y huellas de los cuerpos cifrados. Inicialmente
evitará duplicar trabajos por identidad de catálogo o NZB. La deduplicación
por contenido entre lotes requerirá una decisión posterior sobre dónde
calcular las coincidencias.

El coordinador comprobará la disponibilidad de las páginas antes de confirmar
un manifiesto raíz con las referencias y huellas de las páginas, los sobres
de claves y la ubicación de un inventario paginado de artículos. Los
intervalos del índice cifrado se resolverán contra ese inventario, sin
depender de la base de datos viva del coordinador. Autenticar las entregas de
los workers con sus credenciales operativas y firmar el manifiesto raíz con
una clave operativa del coordinador. La firma de publicación y la clave privada
de restauración cubren funciones distintas. Incluir en el kit la referencia de confianza
para verificar esa firma y comprobar la generación desde la copia externa.
Guardar la referencia a la última generación confirmada, el manifiesto raíz y
sus páginas en el homeserver y en una copia independiente de recuperación fuera
de Usenet. En Usenet, usar tres réplicas como objetivo inicial. Una búsqueda de
generaciones por saltos y con margen queda como recurso auxiliar y debe indicar
la generación hallada y que su actualidad es incierta.

Repartir los `STAT` en barridos rotativos y verificar muestras contra las
huellas de los cuerpos cifrados. El propietario podrá además descifrar
muestras y verificar la autenticidad y los hashes del contenido original.
Incluso a 1.000 consultas por segundo, el barrido completo tardaría 18–19 días.
Distinguir retrasos de propagación, fallos transitorios, ausencias confirmadas
y cuerpos corruptos. El coordinador asignará trabajos de reparación de
ausencias confirmadas y mostrará su estado en **Backup Usenet**.

1. El worker reutilizará cualquier copia cifrada local que coincida con la
   huella registrada. Si falta, descargará los artículos sanos y la paridad
   necesaria del mismo conjunto. El servicio de reparación comprobará la
   concesión vigente del worker y el conjunto asignado antes de entregarle
   la subclave de paridad. El worker la manejará en memoria durante la tarea
   y la descartará al terminar. La clave privada del servicio permanece en
   el servicio.
2. El worker comprobará los cuerpos de datos y de paridad recibidos contra
   el inventario autenticado. Abrirá la paridad y ejecutará PAR2 sobre el
   contenido cifrado. Reconstruirá el cuerpo binario original y comprobará
   su SHA-256 contra el mismo inventario antes de publicarlo. Si la paridad
   disponible es insuficiente o la huella no coincide, el lote quedará
   marcado como degradado. Si el original sigue disponible, el coordinador
   podrá asignar una nueva copia del lote.
3. Republicar con el mismo `Message-ID` solo si el cuerpo es idéntico y la
   ruta admite ese rescate. Si la ruta rechaza el ID, publicar el cuerpo
   reparado con uno nuevo. Para regenerar paridad ausente sin una copia
   cifrada exacta, usar un nonce y un ID nuevos. Verificar los cuerpos en
   Newshosting y confirmar el cambio de inventario en una nueva revisión del
   manifiesto antes de dar el trabajo por cerrado.

La reparación habitual podrá ejecutarse con el entorno del propietario
apagado. La subclave de paridad y los cuerpos reconstruidos no permiten abrir
los datos ni las páginas privadas. Un worker autorizado para la reparación
puede conocer qué artículos pertenecen al mismo conjunto.

Programar simulacros periódicos desde una máquina limpia con el kit y la frase,
con el coordinador y el servicio de reparación apagados.
[RFC 3977 sobre NNTP](https://www.rfc-editor.org/rfc/rfc3977.html)

## Integración propuesta

Crear `reborn-vault` para el formato, cifrado, manifiesto y restauración.
Reutilizar NNTP, yEnc, el motor de transferencias y el codificador de
[`reborn-par2`](../crates/par2/src/lib.rs). Integrar un decodificador PAR2 y
probar la interoperabilidad con conjuntos estándar. Reutilizar de
[`reborn rescue`](progress.md) las comprobaciones y la lógica de rescate que
apliquen. La republicación con el ID original sigue pendiente de validación
real. Coordinar con [el repositorio del coordinador](https://github.com/Reborn288/reborn-coordinator)
los cambios compatibles de protocolo. Los comandos propuestos son
`reborn vault init | sync | ls | verify | repair | restore`. Las operaciones
que abren el material privado se ejecutarán en el entorno de recuperación
del propietario. Evaluar `chacha20poly1305`, `argon2`, `hkdf` y una
implementación de HPKE, y comprobar las dependencias con `cargo deny check`.

## Fases de prueba y criterios de aceptación

| Fase | Criterios de aceptación |
| --- | --- |
| 1. Especificación y vectores | Fijar formato, límites, sobres HPKE, nonces, AAD, IDs, empaquetado PAR2 y confirmación de generaciones. Obtener vectores reproducibles para claves, IDs, trozos, paridad y manifiestos. |
| 2. Ida y vuelta local sin red | Cifrar con la clave pública y restaurar únicamente con la clave privada correspondiente. Rechazar la sustitución de la clave pública y los bloques alterados. Verificar los hashes y el acceso parcial a ficheros vacíos, pequeños o repartidos. Reparar cuerpos cifrados byte a byte con la subclave de paridad ante pérdidas dispersas, consecutivas y mixtas. Comprobar que esa subclave no abre datos ni páginas privadas. Medir RAM, disco temporal y velocidad. |
| 3. Integración con mocks | Probar con `MockNntp` y `coordinator_mock` que los workers completan la copia con la clave pública y que el coordinador confirma lotes con páginas cifradas. Simular retrasos, respuestas perdidas, IDs duplicados, huecos del historial y reasignaciones. Verificar los reintentos con bytes e IDs idénticos y la publicación de un reemplazo si el proveedor rechaza el ID anterior. Reparar con el entorno del propietario apagado y rechazar la entrega de la subclave si la concesión ha caducado o pertenece a otro conjunto. Revisar la pestaña con `VITE_MOCK=1`, incluida la velocidad agregada y el progreso sin doble conteo. |
| 4. Piloto real de unos 10 GB | Requiere autorización expresa. Usar datos sintéticos, la cuenta dedicada de ViperNews y Newshosting para lectura. Medir caudal, cobertura, latencia de propagación, conservación de IDs y disponibilidad al cabo de varias semanas. Restaurar desde una máquina limpia, con el coordinador y el servicio de reparación apagados, un hueco en el historial y pérdidas de datos y paridad inducidas desde el cliente de prueba. |
| 5. Carga inicial e incremental | Requiere autorización expresa para las publicaciones y resultados aceptables del piloto. Priorizar datos irremplazables y lotes cuya fuente esté en riesgo. Ampliar por etapas según caudal y pérdidas observadas. Probar reanudación, prevención de trabajos duplicados, plazos de cierre incremental y restauraciones parciales antes de aumentar el volumen. |
| 6. Operación programada | Medir cobertura y retraso del barrido, proporción de reparación exitosa y tiempo real de restauración. Repetir simulacros periódicos y verificar la copia externa del catálogo, el manifiesto y el kit de recuperación. |

Registrar cada fase según la evidencia obtenida en
[`docs/progress.md`](progress.md). Las pruebas locales y simuladas preceden a
cualquier publicación real.

### Formato mínimo para empezar en disco

Preparar un conjunto sintético reproducible con un volumen pequeño y un
segundo volumen para el caso de un fichero repartido. Fijar en el vector
el tamaño exacto de los trozos cifrados, los artículos y los slices PAR2,
así como el espacio para etiquetas y cabeceras, el relleno reproducible y
el índice mínimo para localizar los bloques de un fichero. Incluir los
SHA-256 esperados del fichero y de los cuerpos binarios de los artículos.
Usar [`par2cmdline` como referencia](../crates/par2/tests/par2cmdline.rs)
para la primera reparación sobre los slices cifrados, una vez abiertos
los bloques de paridad con su subclave.

### Reparación y restauración evaluadas por separado

- **Reparación.** El worker recibe solo la subclave de paridad del conjunto.
  Con el entorno del propietario apagado, reconstruye los cuerpos cifrados
  byte a byte y coincide con los SHA-256 de referencia. Probar pérdidas
  de datos y de paridad, primero dentro del presupuesto y después con
  suficientes pérdidas para que el conjunto sea irrecuperable. En ese
  segundo caso, el lote pasa a degradado y la reparación no se confirma.
- **Restauración.** Desde una máquina limpia, usar solo el kit y la frase
  para abrir el índice de la última generación confirmada y recuperar
  el fichero original. Comprobar el SHA-256 con el coordinador y el
  servicio de reparación apagados. Repetir con un hueco deliberado en el
  historial y pérdidas de datos y paridad dentro del presupuesto.

### Confirmación ante cortes con servidores simulados

Inyectar un corte después de que el servidor de publicación acepte los
artículos pero antes de recibir la respuesta, otro tras publicar el
manifiesto raíz pero antes de guardar la copia externa y otro tras guardar
esa copia pero antes de registrar la confirmación en el coordinador.
Incluir un caso en el que el destino todavía no pueda leer los artículos.

Al reanudar, verificar que una aceptación de subida por sí sola no
confirma el lote. Conciliar los artículos ya presentes y confirmar cada
lote una sola vez en el progreso de grupo. La generación anterior debe
poder restaurarse mientras se completa la nueva. Si la nueva copia externa
ya era válida antes del corte, la reanudación debe reconocerla y dejarla
disponible sin duplicar la confirmación.

### Criterio para ampliar el piloto real

Antes del piloto de 10 GB, acordar por escrito el plazo máximo de
propagación tras cada publicación y el límite de artículos de datos y de
paridad que pueden seguir ausentes o corruptos al cerrarlo. Medir ambas
cifras desde Newshosting y contrastarlas con el presupuesto de reparación
de cada conjunto. Registrar aparte las pérdidas inducidas para la prueba.

Avanzar a la siguiente fase solo si se cumplen los umbrales acordados y
una máquina limpia restaura el **100 % de los ficheros de la muestra** con
los SHA-256 esperados. Si queda un conjunto degradado o la restauración
falla, registrar la causa y repetir la prueba afectada antes de ampliar.
