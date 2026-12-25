<div align="center">

<img src="assets/128x128.png" alt="Teltify Logo" width="110" />

# Teltify

**Reproductor de música nativo en Rust (`iced` + `WGPU` + `WASAPI`), estilo Liquid Glass.**  
Sin Electron, sin Chromium, con consumo mínimo de RAM y CPU.

[![Descargar para Windows](https://img.shields.io/badge/Descargar_Windows-Teltify--Rust.exe-00E5FF?style=for-the-badge&logo=windows)](https://github.com/Bupeex/teltify/releases/latest)
[![Versión](https://img.shields.io/badge/Versión-v1.9.0-4C7DFF?style=for-the-badge)](https://github.com/Bupeex/teltify/releases)
[![Rust](https://img.shields.io/badge/Rust-Native-orange?style=for-the-badge&logo=rust)](https://www.rust-lang.org/)

</div>

---

## Descarga rápida (Windows)

1. Ve a [**Releases (última versión)**](https://github.com/Bupeex/teltify/releases/latest).
2. Descarga **`Teltify-Rust.exe`**.
3. Ejecútalo directamente (incluye **actualizaciones automáticas** desde GitHub Releases).

---

## Características principales

- **Interfaz Liquid Glass nativa (`WGPU`):** fondos dinámicos adaptados a la paleta de cada portada, transiciones fluidas a `60+ FPS` y modo de bajo consumo para gaming.
- **Modo Telfi (`F`):** carrusel Coverflow 3D de portadas HD y letras sincronizadas palabra a palabra estilo Apple Music.
- **Isla Dinámica siempre encima:** controla reproducción, progreso y salto de pista sin hacer `Alt+Tab` mientras juegas o trabajas.
- **Discord Rich Presence con letras en vivo:** muestra `"Escuchando Teltify"` con carátula, barra de tiempo y la línea de letra cantándose en tiempo real.
- **DJ Telfi (IA local):** pídele música por estado de ánimo, género o época y arma colas al instante sin salir de la app.
- **Ecualizador de 10 bandas y efectos DSP en tiempo real:** `Auto preamp`, presets personalizables y efectos (`Underwater`, `Slowed + Reverb`, `8D Audio`, `Echo`, `Chorus`, `Reverb`, `Radio`).
- **Teltify Jam y Social:** escucha sincronizada con amigos, cola compartida, chat y reacciones en vivo.

---

## Atajos útiles

| Tecla | Acción |
| :--- | :--- |
| `Espacio` | Pausar / Reanudar reproducción |
| `F` | Entrar / salir de **Modo Telfi** |
| `Ctrl + K` | Enfocar el buscador |

---

## Compilar desde el código fuente

Requiere **Rust** (`cargo`) en Windows:

```bash
git clone https://github.com/Bupeex/teltify.git
cd teltify
cargo run --release
```

El binario compilado quedará en `target/release/Teltify-Rust.exe`.
