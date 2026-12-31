<img src="assets/org.zero.Video-512.png" width="104" alt="">

# Vídeo Zero

Reproductor local de Rust y Wayland. GStreamer sincroniza audio, vídeo y subtítulos. El cliente conserva el último fotograma disponible y usa libyuv para escalarlo directamente al búfer Wayland. El bucle espera eventos de reproducción y del escritorio. El dibujo de controles se suspende al ocultarlos.

![Vídeo Zero en reproducción con la barra de tiempo y los controles de volumen](capturas/reproduccion.png)

Para compilar y reproducir se necesitan Rust estable con Cargo, Wayland, pkg-config, GStreamer, gst-plugins-base con pbutils, gst-plugins-good, gst-libav, dav1d, libyuv y un portal XDG.

## Instalación

El repositorio incluye el motor de ventanas y todos los iconos. No hace falta clonar otros proyectos ni instalar GTK. En una sesión Wayland, ejecuta `./install.sh` para compilar e instalar el programa en `~/.local/bin` y registrar el lanzador y el icono en el directorio de datos del usuario. No requiere permisos de administrador.

Para probar sin instalar, ejecuta desde la raíz del repositorio

```bash
cargo build --release --locked
./target/release/video-zero
./target/release/video-zero "/ruta/película.mp4"
```

La ventana se puede reducir hasta 288 × 162. El vídeo conserva su proporción y queda centrado. La flecha circular reinicia el vídeo y el reloj permite retomar la posición guardada.

Los controles superpuestos omiten el nombre del archivo. El último volumen se conserva entre vídeos y al volver a abrir la aplicación. La rueda y las flechas ↑ y ↓ lo ajustan en pasos de 5 puntos porcentuales. Al cambiar el volumen, el altavoz cambia de estado y el porcentaje aparece arriba a la izquierda durante 1,25 segundos.

El binario incorpora el complemento Rust de AV1 y lo registra si GStreamer no encuentra dav1ddec. Usa la biblioteca nativa dav1d. El resto de los formatos depende de los complementos instalados. Por defecto se solicita decodificación por software para evitar activar una GPU dedicada. Con `ZERO_VIDEO_HW=1` GStreamer puede elegir el decodificador de hardware. La presentación sigue siendo por memoria compartida. Para reproducir sonido se necesita una salida de audio de GStreamer.

## Siempre en primer plano

En GNOME 51 con Wayland, ejecuta una vez `./gnome/install.sh` con GJS instalado y vuelve a iniciar sesión. La extensión local observa la preferencia de Vídeo Zero y aplica el cambio a sus ventanas, sin sondeo continuo. Otros escritorios requieren su propia integración.

En el menú ⋮, selecciona **Siempre en primer plano** para activar o desactivar la opción. El valor inicial es **No**. Se guarda en `$XDG_STATE_HOME/media-zero/video-above` o en `~/.local/state/media-zero/video-above` y se aplica también a las ventanas nuevas.

## Controles

| Acción | Control |
|---|---|
| Abrir o soltar archivo | Ctrl+O o arrastrar |
| Reproducir o pausar | Espacio, K, P o clic |
| Saltar 10 segundos | ← → |
| Buscar | Arrastrar la barra |
| Volumen y silencio | ↑ ↓, rueda, M |
| Pantalla completa | Doble clic, Intro (también del teclado numérico), F o F11 |
| Velocidad | [ y ] o menú de ajustes |
| Audio, subtítulos, repetir y rotar | Engranaje |
| Cerrar la ventana | Clic derecho y luego clic izquierdo sin mover el puntero. Esc o un clic fuera de la X cancela el cierre. |
| Ver tiempo restante | Pulsar duración |
| Guardar fotograma PNG | Ctrl+Alt+S |
| Ayuda y salir | F1 y Q |

Se puede soltar un SRT sobre la reproducción o elegirlo en Subtítulos. El menú principal permite abrir la carpeta y volver a abrir el vídeo. Si se cerró después de tres segundos y faltaban más de dos, se ofrece retomar. La posición se almacena en `$XDG_STATE_HOME/video-zero` o `~/.local/state/video-zero`. El reproductor publica controles MPRIS en el bus de sesión y solicita inhibición de inactividad durante la reproducción.

El menú permite consultar errores técnicos y reintentar la apertura. Cuando GStreamer identifica un complemento ausente y dispone de un instalador, se ofrece solicitar su instalación. Se recuerdan las opciones de repetición, duración restante y maximización. Ctrl+N abre otra ventana. Los controles accesibles admiten Tab, Mayús+Tab e Intro. MPRIS expone además la pantalla completa, posición, velocidad, duración y volumen.



## Pruebas de códecs

El caso `player::codecs::formats` genera muestras sintéticas de un segundo con FFmpeg. Para cada contenedor comprueba el avance del reloj, la resolución de 160 × 96, píxeles de color y varios búferes de audio decodificado, sin altavoces. Las pistas de audio contienen silencio.

| Contenedor | Vídeo y audio |
|---|---|
| MP4 | H.264 con AAC, HEVC con AAC, AV1 con AAC |
| WebM | VP8 con Vorbis, VP9 con Opus, AV1 con Opus |
| Ogg | Theora con Vorbis |
| AVI | MPEG-4 Parte 2 con MP3, MJPEG con PCM |
| Matroska | MPEG-2 con AC-3, FFV1 con FLAC |
| MOV | ProRes con PCM |

Para repetir los doce casos desde la raíz del proyecto se puede usar `cargo test --locked --release codecs::formats -- --nocapture`.

## Verificación

`cargo test --locked --release` ejecuta las pruebas de Rust. Para probar el programa con un monitor virtual de Mutter usa `./tests/desktop.sh`. La prueba crea una sesión temporal de Wayland y D-Bus y utiliza archivos sintéticos. Requiere Linux, Mutter, dbus-run-session, FFmpeg y gdbus. Las pruebas de Rust requieren FFmpeg con los codificadores indicados arriba.

## Licencia y recursos

El código está disponible bajo [GPL-3.0-or-later](COPYING). El motor de ventanas procede de [Mission Center Zero](https://github.com/Maxdesigna7x/Mission-Center-Zero). Los [iconos simbólicos](media-zero/icons/README.md) conservan sus licencias de origen. El icono de la aplicación se distribuye como parte de su identidad gráfica.


## Controles superpuestos

Al salir el puntero de la ventana o tras dos segundos sin movimiento se ocultan los controles. Mueve el ratón para volver a mostrarlos. Para cambiar el intervalo, define `ZERO_UI_TIMEOUT_MS` en milisegundos antes de iniciar la aplicación, por ejemplo `ZERO_UI_TIMEOUT_MS=3500 video-zero`. Se admiten valores entre 100 y 3600000.
