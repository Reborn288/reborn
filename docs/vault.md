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
anunciada y llevará el estado de cada lote. El worker descargará los artículos
del NZB, comprobará sus segmentos y contrastará el hash del fichero cuando exista
una referencia fiable. Los originales incompletos o corruptos quedarán marcados
para revisión o reintento. El worker cifrará el flujo, generará PAR2 y publicará
el lote. Solo se incorporarán al manifiesto los lotes cuya disponibilidad haya
sido comprobada en Newshosting. La publicación del manifiesto raíz será el punto
de confirmación de cada generación.

Usar las concesiones de trabajo del coordinador para autorizar transiciones de
estado y evitar que un worker con una concesión caducada confirme un lote.
Persistir el inventario de IDs y el material cifrado necesario para reanudar una
publicación interrumpida. Si un reemplazo puede servir los mismos bytes, conserva
los IDs. Si necesita regenerarlos, asigna una generación nueva con claves e IDs
nuevos. El coordinador debe poder recuperarse de una caída entre publicación y
confirmación, y seguir admitiendo workers sin soporte para la bóveda.

## Claves y material de recuperación

- Generar una clave maestra aleatoria. Argon2id deriva la clave que la protege a
  partir de una frase de al menos ocho palabras elegidas al azar y, si se
  configura, un fichero de clave. Usar una sal aleatoria de 128 bits. Elegir
  memoria, pases y paralelismo al crear la bóveda según el hardware previsto
  para recuperar, y guardar dichos parámetros con la versión del formato.
  Cambiar la frase o el coste de Argon2id implica volver a proteger la clave
  maestra, sin recifrar los datos.
- Derivar claves con HKDF y contextos separados para datos, paridad, localización,
  manifiestos y deduplicación. Entregar a cada worker autorizado solo las subclaves
  de su lote mediante un canal autenticado y cifrado. El coordinador conserva
  referencias y estado. Para automatizar la asignación, un proceso de confianza
  separado autorizará y entregará las subclaves y escribirá el manifiesto.
  Mantener la frase y la clave maestra fuera de los workers y del coordinador.
  Usar `reborn_core::Secret` y `reborn_core::redact` para impedir que las claves o
  credenciales lleguen a logs o diagnósticos.
- El kit incluirá el ID de bóveda, versión del formato, sal, parámetros de
  Argon2id, clave maestra protegida e instrucciones y ubicación para recuperar el
  último manifiesto confirmado. Si se usa fichero de clave, incluir su copia en
  el plan de custodia. Guardar la frase en dos sitios físicos separados. La
  custodia 2 de 3 con Shamir es opcional y debe probarse si se adopta. La
  restauración depende de conservar todo el material requerido.

[RFC 9106 sobre Argon2id](https://www.rfc-editor.org/rfc/rfc9106.html)

## Formato y publicación

- Concatenar los ficheros en volúmenes inmutables de unos 1 GiB para la carga
  inicial. Para incrementales, evaluar 64 y 256 MiB y cerrar el lote cuando se
  llene o venza el plazo máximo de espera. Cada fichero podrá ocupar varios
  intervalos. Mantener un tamaño uniforme de cuerpo binario por artículo, de
  unos 700 kB, con relleno en el último artículo cuando haga falta. El tamaño
  transmitido puede variar por el escapado de yEnc y las cabeceras.
- Cifrar los datos con XChaCha20-Poly1305 en trozos autenticados de hasta
  64 KiB. Derivar una clave por volumen y generación. Usar un contador único
  por trozo bajo esa clave. Incluir en los datos autenticados adicionales la
  versión del formato, la identidad y generación del volumen, la posición y
  la longitud del trozo. Empaquetar trozos completos en los artículos para
  leer solo los que cubran el fichero solicitado cuando los datos estén íntegros.
- Generar PAR2 sobre los bloques cifrados con un 10–15 % inicial de redundancia.
  Encapsular un slice de datos por artículo y cifrar y autenticar cada bloque de
  recuperación por separado. Elegir un tamaño de slice que permita encajar el
  bloque de recuperación con su cabecera y etiqueta en un solo artículo.
  Completar los cuerpos binarios con relleno de transporte fuera de los slices.
  La pérdida de un artículo debe costar como máximo un slice de datos o de
  recuperación. Replicar o proteger los metadatos PAR2 para evitar que dependan
  de un solo artículo. Recuperar un artículo perdido puede requerir otros
  artículos del mismo conjunto de paridad.
- Derivar la parte izquierda del `Message-ID` mediante HMAC con el tipo de
  artículo, la generación, el ID de volumen y la posición. Usar un dominio
  válido común de la aplicación. Mantener nombres y asuntos opacos y aplicar
  límites de envío a los grupos acordados. El cifrado protege el contenido y
  el índice. Los proveedores siguen viendo metadatos de publicación, tiempos
  y volúmenes de tráfico. Comprobar en el piloto que el ID publicado permite
  localizar y autenticar el cuerpo en Newshosting.

[Especificación PAR2](https://parchive.github.io/doc/Parity%20Volume%20Set%20Specification%20v2.0.html) ·
[RFC 5536 sobre el formato de Netnews](https://www.rfc-editor.org/rfc/rfc5536.html)

## Índice, verificación y reparación

El manifiesto será versionado, paginado, comprimido y autenticado mediante cifrado.
Guardará rutas, tamaños, hashes e intervalos por fichero, junto con las
referencias necesarias para localizar datos y paridad. La deduplicación usará
HMAC del hash del contenido en los registros de coincidencias. Publicar las
páginas y comprobar su disponibilidad antes de confirmar el manifiesto raíz.
Guardar la referencia a la última generación confirmada, el manifiesto raíz y
sus páginas en el homeserver y en una copia independiente de recuperación fuera
de Usenet. En Usenet, usar tres réplicas como objetivo inicial. Una búsqueda de
generaciones por saltos y con margen queda como recurso auxiliar y debe indicar
la generación hallada y que su actualidad es incierta.

Repartir los `STAT` en barridos rotativos y descargar muestras con verificación
criptográfica del cuerpo. Incluso a 1.000 consultas por segundo, el barrido
completo tardaría 18–19 días. Distinguir retrasos de propagación, fallos
transitorios, ausencias confirmadas y cuerpos corruptos. Intentar recuperar los
bytes cifrados exactos desde el material de reintento o mediante PAR2.
Republicar con el mismo ID solo si la ruta admite ese rescate, y comprobar en
Newshosting el cuerpo restaurado. Si la ruta rechaza el ID, publicar el
reemplazo con IDs nuevos y actualizar el manifiesto de forma atómica.
Programar simulacros periódicos desde una máquina limpia con el kit y la frase,
con el coordinador apagado.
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
`reborn vault init | sync | ls | verify | repair | restore`. Evaluar
`chacha20poly1305`, `argon2`, `hkdf` y `hmac` y comprobar las dependencias con
`cargo deny check`.

## Fases de prueba y criterios de aceptación

| Fase | Criterios de aceptación |
| --- | --- |
| 1. Especificación y vectores | Fijar formato, límites, gestión de claves, nonces, AAD, IDs, empaquetado PAR2 y confirmación de generaciones. Obtener vectores reproducibles para claves, IDs, trozos, paridad y manifiestos. |
| 2. Ida y vuelta local sin red | Cifrar, empaquetar y restaurar ficheros vacíos, pequeños y repartidos entre volúmenes. Verificar los hashes y el acceso parcial. Rechazar claves erróneas y bloques movidos o alterados. Recuperar dentro del presupuesto de paridad con pérdidas dispersas, consecutivas y mixtas de datos y paridad. Medir RAM, disco temporal y velocidad. |
| 3. Integración con mocks | Usar `MockNntp` y `coordinator_mock` para simular los dos proveedores, propagación tardía, IDs duplicados, publicación aceptada con respuesta perdida y caída o reasignación de workers. Comprobar que los reintentos conservan bytes e IDs, que se publica el reemplazo si falla el rescate con el mismo ID y que un hueco antiguo del manifiesto no impide restaurar la generación confirmada. |
| 4. Piloto real de unos 10 GB | Requiere autorización expresa. Usar datos sintéticos, la cuenta dedicada de ViperNews y Newshosting para lectura. Medir caudal, cobertura, latencia de propagación, conservación de IDs y disponibilidad al cabo de varias semanas. Restaurar desde una máquina limpia, con el coordinador apagado, un hueco en el historial y pérdidas de datos y paridad inducidas desde el cliente de prueba. |
| 5. Carga inicial e incremental | Requiere autorización expresa para las publicaciones y resultados aceptables del piloto. Priorizar datos irremplazables y lotes cuya fuente esté en riesgo. Ampliar por etapas según caudal y pérdidas observadas. Probar reanudación, deduplicación, plazos de cierre incremental y restauraciones parciales antes de aumentar el volumen. |
| 6. Operación programada | Medir cobertura y retraso del barrido, proporción de reparación exitosa y tiempo real de restauración. Repetir simulacros periódicos y verificar la copia externa del catálogo, el manifiesto y el kit de recuperación. |

Registrar cada fase según la evidencia obtenida en
[`docs/progress.md`](progress.md). Las pruebas locales y simuladas preceden a
cualquier publicación real.
