<p align="center">
  <img src="assets/branding/banner.jpeg" width="100%" alt="RSPDF | Spatial PDF Studio">
</p>

<h1 align="center">RSPDF</h1>
<p align="center"><strong>Spatial PDF Studio</strong><br>Next-gen PDF workspace</p>

<p align="center">
  <a href="README.md">English</a> · <a href="README.es.md">Español</a>
</p>

<p align="center">
  <img alt="Windows x64" src="https://img.shields.io/badge/Windows-x64-111424">
  <img alt="Written in Rust" src="https://img.shields.io/badge/Rust-native-FF4A22">
  <a href="LICENSE"><img alt="GPL v3 exclusivamente" src="https://img.shields.io/badge/License-GPL--3.0--only-4C3699?labelColor=F5F4F1"></a>
  <img alt="PDFium runs in AppContainer" src="https://img.shields.io/badge/PDFium-AppContainer-FF8330">
</p>

RSPDF es un espacio de trabajo nativo de Windows para leer, anotar y editar PDF localmente. Integra navegación, organización de páginas y vista previa de impresión en una aplicación de escritorio.

## Qué puedes hacer

| Espacio de trabajo | Funciones |
| --- | --- |
| Lectura | Pestañas, recientes, navegación por miniaturas, zoom y búsqueda y selección de texto según permisos. |
| Edición y anotaciones | Notas, marcado, firmas visuales, objetos de texto e imagen, marcas de agua y deshacer o rehacer en ediciones compatibles. |
| Organización y salida | Reordenar, combinar o dividir páginas, exportar imágenes, ejecutar OCR local e imprimir con vista previa y ajustes de papel. |

La interfaz admite español e inglés, temas claro y oscuro y escalado DPI de Windows.

## Descarga

Consulta [GitHub Releases](https://github.com/zerfert/RSPDF/releases) para obtener el instalador oficial. RSPDF requiere Windows 10 versión 1809 o posterior en x64. El OCR local requiere el paquete de idioma correspondiente de Windows. La instalación es por usuario y Windows confirma la asociación predeterminada de PDF.

## Privacidad y seguridad

Los documentos se procesan en el equipo. RSPDF no requiere cuenta ni envía telemetría. El instalador incluye PDFium, que se verifica antes de ejecutarse en un AppContainer sin capacidades. Las operaciones respetan los permisos del PDF y el guardado compatible valida la salida antes de publicarla. El canal de actualizaciones está desactivado hasta configurar una clave de verificación de producción. Consulta la [política de seguridad](SECURITY.md).

## Compilar en Windows x64

Usa la versión fijada de Rust y el archivo de dependencias publicado.

```powershell
rustup toolchain install 1.101.0-x86_64-pc-windows-gnu --profile minimal
$toolchain = '1.101.0-x86_64-pc-windows-gnu'
$sysroot = rustc "+$toolchain" --print sysroot
$env:Path = "$(Join-Path $sysroot 'lib/rustlib/x86_64-pc-windows-gnu/bin/self-contained');$env:Path"
$cargoHome = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $env:USERPROFILE '.cargo' }
$env:CARGO_ENCODED_RUSTFLAGS = @('--remap-path-prefix', "$($PWD.Path)=/rspdf",
    '--remap-path-prefix', "$cargoHome=/cargo") -join [char]31
cargo +1.101.0-x86_64-pc-windows-gnu build --release --locked
.\target\release\rspdf.exe
```

La compilación desde el código fuente inicia en modo de lectura básica cuando PDFium no está disponible. Consulta el motor compatible y sus avisos en [dependencias](docs/DEPENDENCIES.md) y [licencias de terceros](docs/engines/LICENSES.md).

## Proyecto

El código propio de RSPDF está bajo [GPL v3 exclusivamente](LICENSE) con un [permiso de enlace §7](LICENSE-EXCEPTION). El [manifiesto de autorización](LICENSE-EXCEPTION-MANIFEST.json) está vacío. La distribución binaria sigue bloqueada. [Código fuente](https://github.com/zerfert/RSPDF) · [Informar de un problema](https://github.com/zerfert/RSPDF/issues) · [GitHub Sponsors](https://github.com/sponsors/zerfert)

Consulta el [código fuente correspondiente y sus condiciones](SOURCE.md).

[Política de privacidad](PRIVACY.md)
