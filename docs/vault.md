# Bóveda cifrada de Reborn

**Estado:** propuesta de diseño. El prototipo se probó en disco y con
servidores simulados. La implementación en Reborn y el piloto en Usenet
siguen pendientes.

## Alcance e hipótesis

La bóveda creará una copia cifrada adicional del contenido que hoy reside en
Usenet, estimado en **1 PB decimal**. Los workers descargarán los originales
desde Newshosting y publicarán los lotes cifrados en ViperNews con perfiles
dedicados al backup. Newshosting será también el destino de verificación y
lectura durante la restauración. Se guardarán el catálogo, los NZB y el kit
de recuperación fuera de Usenet. Los datos irremplazables tendrán prioridad y,
si deben sobrevivir a una pérdida general de Usenet, necesitarán una copia en
un destino independiente.

| Magnitud | Estimación inicial |
| --- | ---: |
| Descarga del origen | ~1 PB |
| Subida con el 10–15 % de paridad | 1,10–1,15 PB |
| Artículos de unos 700 kB, incluida la paridad | ~1.570–1.640 millones |
| Inventario bruto por copia a 64–80 bytes por artículo | ~100–130 GB |
| Disco temporal por volumen activo de 1 GiB | ~1,10–1,15 GiB de datos cifrados y paridad, más espacio de trabajo |
| Subida a 1 Gbps efectivo sostenido | 102–106 días |
| Subida a 250 Mbps efectivos sostenidos | 13–14 meses |
| Restauración completa a 1 Gbps efectivo sostenido | ~93 días |

Las estimaciones suponen descarga y subida en paralelo y excluyen la expansión
de yEnc, el relleno, los metadatos, las verificaciones y los reintentos. El
caudal efectivo y la propagación entre ambos proveedores se medirán en el
piloto. Newshosting limita cada cuenta a una IP simultánea. Antes del piloto,
asignar los perfiles de lectura y publicación por sede y verificar las
conexiones e IP simultáneas admitidas por cada cuenta. Usar cuentas adecuadas
por sede o una salida común según esas condiciones. Para compartir una cuenta
de ViperNews entre sedes, confirmar su uso simultáneo con el proveedor.
Confirmar también el volumen previsto, el ritmo sostenible y los grupos
admitidos antes de escalar. La cifra del inventario corresponde a una copia
sin contar las réplicas ni las revisiones retenidas.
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
Guardar puntos de reanudación por volumen, con la identidad del NZB y el
desplazamiento en el fichero de origen. Persistir el inventario de IDs y el
material cifrado de los volúmenes en curso. Para un fichero de 50–100 GB,
reanudar desde el último límite de volumen sellado y persistido con
[`open(offset)` del origen NZB](../crates/worker/src/nzb_source.rs). Si un
reemplazo puede servir los mismos bytes, conserva los IDs. Si necesita
regenerarlos, asigna una generación nueva con claves e IDs nuevos. El
coordinador debe poder recuperarse de una caída entre publicación y
confirmación, y seguir admitiendo workers sin soporte para la bóveda.

Reservar almacenamiento temporal para los volúmenes cifrados y la paridad
en curso. Limitar la concurrencia según el espacio disponible, medir el
pico de disco adicional de la reparación y liberar los temporales cuando
el volumen pueda recuperarse con el material ya verificado. La subida
colaborativa habitual conserva su ruta actual de transferencia sin
este almacenamiento de bóveda.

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
- Mostrar el espacio temporal estimado y disponible en cada worker de backup.
  Cuando no haya espacio suficiente, informar de por qué el trabajo está en espera.
- El propietario podrá iniciar y pausar la cola de backup. Cada colaborador
  podrá consultar y pausar su aportación. La vista operativa usa identificadores,
  fases, métricas y errores redactados. El índice con rutas y hashes de los
  ficheros se abre desde el entorno de restauración del propietario.

## Claves y material de recuperación

- Generar el par de claves de la bóveda en el entorno de recuperación del
  propietario. La **clave privada** quedará bajo su custodia. La herramienta
  de subida, los workers y el coordinador recibirán la **clave pública** de
  ese par. Verificar su huella al configurar cada worker para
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
- Alojar el servicio de reparación en un equipo de confianza bajo control
  del propietario, con identidad y almacén de claves propios. Para el
  piloto, usar un host separado del coordinador. El coordinador asignará
  las reparaciones y el servicio comprobará la concesión vigente antes
  de abrir el sobre del conjunto.
- Generar dos claves operativas independientes para el coordinador y el
  kit protegido del propietario. La clave de localización permite calcular
  los IDs de las réplicas raíz. La clave de inventario permite cifrar y
  abrir el manifiesto raíz y el inventario operativo. La clave privada del
  propietario sigue siendo necesaria para abrir los archivos y el índice
  privado. Los workers recibirán las referencias autenticadas de su tarea.
- Argon2id protegerá la clave privada en el kit a partir de una frase de al
  menos ocho palabras elegidas al azar y, si se configura, un fichero de
  clave. Usar una sal aleatoria de 128 bits. Elegir memoria, pases y
  paralelismo según el hardware previsto para recuperar y guardar dichos
  parámetros con la versión del formato. Para cambiar la frase o el coste
  de Argon2id, volver a proteger la clave privada. Usar
  `reborn_core::Secret` y `reborn_core::redact` para evitar que las claves
  temporales o credenciales lleguen a logs o diagnósticos.
- El kit incluirá el ID de bóveda, versión del formato, sal, parámetros de
  Argon2id, clave privada y claves operativas protegidas, clave pública de
  firma de confianza, ubicación externa y una revisión conocida para iniciar
  la búsqueda de emergencia. Refrescar periódicamente la revisión conocida
  en las copias del kit. Si se usa fichero de clave, incluir su copia en el
  plan de custodia. Guardar la frase en dos sitios físicos separados. La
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
  fuera de los slices. Generarlo con una función seudoaleatoria con una
  clave derivada de la subclave de paridad para ese uso y con la identidad
  del conjunto, el tipo de bloque y su posición. El relleno permanece
  idéntico si cambia el `Message-ID`. La pérdida de un artículo
  debe costar como máximo un slice de datos o de recuperación. Los metadatos
  PAR2 usarán identificadores opacos. Guardar los paquetes necesarios para
  reconstruir el conjunto, incluidos Main, File Description e IFSC,
  cifrados con la subclave de paridad y referenciados por la página de
  inventario del volumen. Guardar una copia externa y réplicas cifradas
  en Usenet. Recuperar un artículo perdido puede requerir otros del conjunto.
- Asignar IDs opacos con aleatoriedad criptográfica a datos, paridad y
  páginas del índice e inventario. Registrar los IDs en el inventario o en
  la página superior del árbol. Para las tres réplicas del manifiesto raíz,
  calcular la parte izquierda del `Message-ID` con HMAC-SHA-256 sobre el
  ID de bóveda, la revisión y el número de réplica, usando la clave de
  localización. Usar un dominio válido común de la aplicación y una
  codificación inequívoca. Persistir cada revisión y los cuerpos de sus
  réplicas antes de publicarla. Reusar sus IDs solo para repetir los mismos
  cuerpos. Una revisión nueva recibe un número nuevo.
- Mantener nombres y asuntos opacos y aplicar límites de envío a los
  grupos acordados. Los proveedores siguen viendo metadatos de publicación,
  tiempos y volúmenes de tráfico. Comprobar en el piloto que el ID
  publicado permite localizar y autenticar el cuerpo en Newshosting.

[Especificación PAR2](https://parchive.github.io/doc/Parity%20Volume%20Set%20Specification%20v2.0.html) ·
[RFC 5536 sobre el formato de Netnews](https://www.rfc-editor.org/rfc/rfc5536.html) ·
[RFC 2104 sobre HMAC](https://www.rfc-editor.org/rfc/rfc2104.html)

## Índice, verificación y reparación

El manifiesto será versionado y paginado. Cada worker entregará páginas
comprimidas y cifradas para el propietario con las rutas, tamaños, hashes e
intervalos de su lote. El coordinador gestionará un inventario operativo con
IDs de artículos, tamaños y huellas de los cuerpos cifrados. Inicialmente
evitará duplicar trabajos por identidad de catálogo o NZB. La deduplicación
por contenido entre lotes requerirá una decisión posterior sobre dónde
calcular las coincidencias.

Usar un árbol con dos niveles bajo el manifiesto raíz. La raíz apunta a
páginas de directorio y estas a páginas de lotes o volúmenes. Tomar como
punto de partida unas mil referencias por nivel y una raíz de menos de
100 kB. Guardar en la base de datos del coordinador solo el estado
operativo a nivel de lote o volumen. Almacenar las páginas inmutables
fuera de SQL y reutilizar las que sigan vigentes entre revisiones.
Medir el tamaño, el coste de lectura y el volumen reescrito al añadir o
reparar un lote con un inventario sintético representativo de 1 PB.

Autenticar las entregas de los workers y firmar el manifiesto raíz con
una clave operativa del coordinador. Aplicar cifrado autenticado con la
clave de inventario a la raíz firmada, las páginas de directorio y las
páginas de inventario, con nonces únicos e identidad de cada objeto
autenticada. Las referencias incluyen las huellas de los objetos hijos
y sus ubicaciones. Las páginas privadas conservan el cifrado para el
propietario. Los intervalos de archivos se resolverán contra el
inventario exportado.

Guardar el manifiesto raíz, los directorios, las páginas del inventario,
las páginas privadas y los sobres en el homeserver y en una copia
independiente fuera de Usenet. Replicar en Usenet la raíz y todas las
páginas necesarias para restaurar, con tres copias por objeto como
objetivo inicial. Verificar la copia externa y la lectura de los objetos
referenciados en Newshosting antes de publicar la raíz localizable.
Actualizar de forma atómica la referencia externa a la última revisión
confirmada tras verificar la publicación de la raíz. Conservar la revisión
anterior y sus dependencias durante la transición.

### Dos rutas de restauración

- **Desde la copia externa.** Con el kit, la frase y la copia del
  homeserver o la copia independiente, abrir directamente la revisión
  confirmada. Verificar la firma y las huellas de las páginas. Leer
  de Usenet los bloques de datos y de paridad necesarios.
- **Emergencia con Usenet.** Con el kit, la frase y acceso de lectura,
  calcular los IDs de las réplicas raíz a partir de la revisión conocida
  y buscar en una ventana acotada por delante y por detrás. Probar las
  demás réplicas cuando una falte o sea inválida. Continuar ante huecos y
  elegir la revisión más alta de las consultadas con raíz válida y
  dependencias recuperables para los archivos solicitados. Mostrar la
  revisión elegida, el intervalo consultado y si se usó una anterior.
  La búsqueda acotada puede dejar fuera revisiones más recientes.
  Descargar las páginas referenciadas y los bloques necesarios desde Usenet.

### Verificación y reparación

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
alternando las dos rutas, con el coordinador y el servicio de reparación
apagados.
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
del propietario. Evaluar `chacha20poly1305`, `argon2`, `hkdf`, `hmac` y una
implementación de HPKE. Comprobar la compatibilidad con las versiones de
`sha2` y `digest` del workspace y ejecutar `cargo deny check`.

## Fases de prueba y criterios de aceptación

| Fase | Criterios de aceptación |
| --- | --- |
| 1. Especificación y vectores | Fijar formato, límites, sobres HPKE, nonces, AAD, IDs de raíces y artículos, empaquetado PAR2, árbol paginado y confirmación de revisiones. Obtener vectores reproducibles para claves, IDs, trozos, paridad y manifiestos. |
| 2. Ida y vuelta local sin red | Cifrar con la clave pública y restaurar únicamente con la clave privada correspondiente. Rechazar la sustitución de la clave pública y los bloques alterados. Verificar los hashes y el acceso parcial a ficheros vacíos, pequeños o repartidos. Reparar cuerpos cifrados byte a byte con la subclave de paridad ante pérdidas dispersas, consecutivas y mixtas. Comprobar que esa subclave no abre datos ni páginas privadas. Medir RAM, disco temporal y velocidad. |
| 3. Integración con mocks | Probar con `MockNntp` y `coordinator_mock` que los workers completan la copia con la clave pública y que el coordinador confirma lotes con páginas cifradas. Simular retrasos, respuestas perdidas, IDs duplicados, huecos del historial y reasignaciones. Verificar los reintentos con bytes e IDs idénticos y la publicación de un reemplazo si el proveedor rechaza el ID anterior. Cortar un fichero que abarque varios volúmenes y comprobar que la reanudación no relee los volúmenes ya sellados y persistidos. Probar ambas rutas de restauración. Reparar con el entorno del propietario apagado y rechazar la entrega de la subclave si la concesión ha caducado o pertenece a otro conjunto. Revisar la pestaña con `VITE_MOCK=1`, incluida la velocidad agregada y el progreso sin doble conteo. |
| 4. Piloto real de unos 10 GB | Requiere autorización expresa. Usar datos sintéticos y los perfiles dedicados de ViperNews y Newshosting. Medir caudal, cobertura, latencia de propagación, conservación de IDs y disponibilidad al cabo de varias semanas. Ejecutar las dos pruebas de restauración desde una máquina limpia con pérdidas inducidas desde el cliente de prueba. |
| 5. Carga inicial e incremental | Requiere autorización expresa para las publicaciones y resultados aceptables del piloto. Priorizar datos irremplazables y lotes cuya fuente esté en riesgo. Ampliar por etapas según caudal y pérdidas observadas. Probar reanudación, prevención de trabajos duplicados, plazos de cierre incremental y restauraciones parciales antes de aumentar el volumen. |
| 6. Operación programada | Medir cobertura y retraso del barrido, proporción de reparación exitosa y tiempo real de restauración. Repetir simulacros periódicos y verificar la copia externa del catálogo, el manifiesto y el kit de recuperación. |

Registrar cada fase según la evidencia obtenida en
[`docs/progress.md`](progress.md). Las pruebas locales y simuladas preceden a
cualquier publicación real.

### Resultado de la primera prueba local

El 16 de diciembre de 2026 se ejecutó un prototipo temporal con datos
sintéticos. El lote contenía cuatro ficheros de **25.167.000 bytes** en total,
incluido un fichero vacío y otro repartido entre dos volúmenes. Se cifró con
XChaCha20-Poly1305 y se protegieron las claves de volumen y de paridad con
sobres HPKE separados. El codificador PAR2 de Reborn generó seis bloques de
paridad para cuarenta bloques de datos. Se usó `par2cmdline` 0.8.1 como
decodificador de referencia.

| Comprobación local | Resultado |
| --- | --- |
| Dos bloques de datos y uno de paridad ausentes en el primer volumen | Los dos bloques de datos se reconstruyeron byte a byte con los dos bloques de paridad restantes. |
| Dos bloques de datos consecutivos ausentes en el segundo volumen | Ambos bloques de datos se reconstruyeron byte a byte. |
| Acceso del proceso de reparación | Solo recibió la subclave de paridad de cada conjunto. Se rechazó el intento de abrir los datos y el índice privado con esa subclave. |
| Cuatro bloques de datos ausentes con tres de paridad | El conjunto se clasificó como degradado. |
| Restauración con el kit protegido por Argon2id y la frase de prueba | Los cuatro ficheros coincidieron con los originales byte a byte y por SHA-256. |

El ensayo se ejecutó íntegramente en disco. La evidencia corresponde al
prototipo y al decodificador de referencia, dentro del alcance de la fase 2.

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

### Prueba de reparación delegada

El worker recibe solo la subclave de paridad del conjunto. Con el entorno
del propietario apagado, reconstruye los cuerpos cifrados byte a byte y
coincide con los SHA-256 de referencia. Probar pérdidas de datos y de
paridad, primero dentro del presupuesto y después con suficientes
pérdidas para que el conjunto sea irrecuperable. En ese segundo caso,
el lote pasa a degradado y la reparación no se confirma.

Para reconstruir un volumen, ordenar los slices por su posición numérica
explícita. El orden de serialización de las entradas del inventario puede
cambiar al cifrar, exportar o volver a leer sus páginas.

### Dos pruebas de restauración desde cero

Ejecutar cada prueba en una máquina limpia, con el kit, la frase y acceso
de lectura a Usenet, y con el coordinador y el servicio de reparación
apagados. Repetir con un fichero repartido entre dos volúmenes y pérdidas
inducidas de datos y paridad dentro del presupuesto. Aceptar cada prueba
cuando todos los ficheros restaurados coincidan con los SHA-256 originales.

1. **Con copia externa.** Dar acceso a la copia independiente y apagar
   también el homeserver. Ocultar las réplicas raíz de Usenet. El proceso
   debe abrir directamente la revisión confirmada, validar su firma y sus
   páginas y recuperar los datos desde Usenet.
2. **Solo con Usenet.** Mantener apagado el homeserver y retirar el acceso
   a la copia independiente. Dar al kit una revisión anterior conocida.
   Ocultar todas las réplicas de una revisión intermedia, dañar o retirar
   una réplica de la revisión objetivo y dejar una referencia más reciente
   incompleta. El proceso debe saltar el hueco, probar otra réplica,
   descartar la referencia incompleta y recuperar desde Usenet las páginas
   y los ficheros de la revisión válida. Debe informar del intervalo
   consultado y la revisión usada. Probar también el aviso cuando ninguna
   revisión del intervalo sea recuperable.

### Confirmación ante cortes con servidores simulados

Inyectar un corte después de que el servidor de publicación acepte los
artículos pero antes de recibir la respuesta. Probar también un corte
mientras se prepara la copia externa, otro tras publicar el manifiesto
raíz pero antes de actualizar la referencia externa a la revisión
confirmada y otro tras actualizar esa referencia pero antes de registrar
la confirmación en el coordinador. Incluir un caso en el que el destino
todavía no pueda leer los artículos.

Al reanudar, verificar que una aceptación de subida por sí sola no
confirma el lote. Conciliar los artículos ya presentes y confirmar cada
lote una sola vez en el progreso de grupo. La generación anterior debe
poder restaurarse mientras se completa la nueva. Si la referencia externa
ya apuntaba a la nueva revisión antes del corte, la reanudación debe
reconocerla sin duplicar la confirmación.

### Resultado de la simulación con servidores locales

El 16 de diciembre de 2026 se ejecutó el prototipo con dos instancias de
`MockNntp`, una de publicación y otra de lectura, y `CoordinatorMock`.
Se usaron los mismos cuatro ficheros sintéticos de la prueba local, con
dos workers lógicos y dos lotes.

| Comprobación simulada | Resultado |
| --- | --- |
| Reparto y reintento | Los workers reclamaron lotes distintos. Tras el corte, el prototipo reencoló explícitamente el lote interrumpido en el mock. La nueva asignación usó otra concesión y el coordinador rechazó la confirmación anterior. |
| Publicación y propagación | Tras aceptar un artículo y perder la respuesta, el prototipo encontró el mismo ID y cuerpo en el servidor de publicación. Esperó a que el lector tuviera el artículo y sus metadatos. Los dos lotes se confirmaron una sola vez. |
| Cortes al confirmar | Se interrumpió la preparación de la copia externa, la actualización de su referencia tras publicar la raíz y el registro en el coordinador. La revisión anterior se pudo restaurar antes de confirmar la nueva. La reanudación conservó el progreso sin duplicarlo. |
| Restauración con copia externa | Un proceso nuevo abrió directamente el manifiesto externo con el coordinador apagado y las réplicas raíz retiradas del lector. Reconstruyó dos bloques de datos con PAR2 aunque faltaba un bloque de paridad, y restauró los cuatro archivos con los SHA-256 originales. |
| Restauración de emergencia | Otro proceso usó el kit, la frase y el lector NNTP local. Encontró la revisión 43 por una réplica alternativa, pese al hueco de la 42 y a una 44 incompleta. Recuperó los mismos cuatro archivos y dio un error explícito al retirar todas las revisiones recuperables del intervalo. |

El primer intento de restauración del prototipo detectó que un inventario
serializado por orden de texto podía colocar la posición 10 antes de la 2.
Tras ordenar por posición numérica, ambas rutas superaron las
comprobaciones. Este ensayo usó Base64 para transportar los cuerpos por
NNTP y ejecutó la restauración en procesos separados en el mismo equipo.
La integración completa de los workers y la pestaña, la prueba en una
máquina distinta y el piloto con proveedores reales siguen pendientes.

### Criterio para ampliar el piloto real

Antes del piloto de 10 GB, acordar por escrito los umbrales y cómo
medirlos. Usar estos valores como punto de partida.

| Métrica | Umbral inicial propuesto |
| --- | --- |
| Propagación ViperNews → Newshosting | Percentil 95 de hasta 15 min desde la aceptación de publicación. Marcar ausencia provisional tras 6 h y confirmar para reparación tras 24 h. Informar por separado los artículos que siguen pendientes. |
| Pérdidas o corrupción iniciales | Hasta el 0,1 % por volumen, antes de reparar. |
| Pérdidas acumuladas | Hasta el 0,5 % tras una ventana acordada de 2–4 semanas y cero conjuntos degradados al cierre. |
| Estabilidad durante carga continua | Menos del 2 % de tráfico adicional de subida por reintentos y sin limitación sostenida de caudal. Registrar si un rescate conserva el ID original o requiere uno nuevo. |
| Restauración | El 100 % de los ficheros de la muestra con los SHA-256 esperados en ambas rutas. |

Medir la disponibilidad desde Newshosting. Registrar los porcentajes,
el número de artículos de datos y de paridad afectados y los conjuntos
correspondientes. Comparar las pérdidas de cada conjunto con su presupuesto
de reparación y registrar aparte las inducidas. Ampliar cuando se cumplan
los umbrales acordados y pasen ambas restauraciones. Si falla un criterio,
registrar la causa y repetir la prueba afectada antes de ampliar.
