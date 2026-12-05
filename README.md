# Nord VST

Motor de áudio DSP e plugin **VST3 / CLAP + app standalone** escrito em **Rust** (`nih-plug` + `egui`) para carregar e tocar bancos `.npno` próprios em DAWs no **Linux** e no **Windows x64**.

**Stack:** Rust (edition 2024) · `nih-plug` (VST3/CLAP/Standalone) · `egui` · `nord-format` · DSP em tempo real

> **Aviso:** projeto independente e não oficial de pesquisa em áudio e DSP. **Nenhum arquivo `.npno`, sample de áudio ou material proprietário de terceiros está incluído neste repositório** — o usuário aponta localmente para suas próprias bibliotecas.

![Interface do Nord VST](docs/preview.png)

---

## Principais recursos

- **Motor DSP em Rust (`nord-engine`):** leitura de bancos `.npno` com interpolador sinc antialias contínuo por afinação, modelagem de timbre (`Off / Soft / Mid / Bright`), Soft acústico por camadas de sample ou EQ clássico, ganho nativo do cabeçalho NPNO, compressão dinâmica (`Off / 1 / 2 / 3`), *Long Sustain* e ressonância simpática experimental.
- **Dois racks independentes (Layer A + B):** permite somar duas bibliotecas de piano em paralelo com polifonia, vozes e faders de volume independentes (carregamento assíncrono fora do callback de áudio).
- **Expressividade MIDI completa:** suporte a sustain contínuo (`CC64` com meio-pedal), sostenuto (`CC66`), pedal suave (`CC67`), curva/calibração de velocity e monitor MIDI em tempo real.
- **Plugin VST3, CLAP e Standalone (`nord-vst3`):** interface nativa em `egui` (1120×780) com parâmetros automatizáveis no DAW (testado no REAPER em Linux e Windows x64).
- **Ferramentas auxiliares (`npno-probe` e binários de auditoria):** inspeção de cabeçalhos/camadas `.npno` e auditoria acústica/dinâmica offline.

---

## Estrutura do repositório

```text
.
├── nord-engine/   # Motor DSP em Rust (resampling, timbre, sustain, ressonância e utilitários de auditoria)
├── nord-vst3/     # Plugin VST3/CLAP + binário standalone (nih-plug + egui), xtask e scripts Linux/Windows
├── npno-probe/    # CLI para inspecionar metadados e amostras de arquivos .npno
└── docs/          # Prévia visual da interface
```

---

## Como compilar

### Pré-requisitos

- Toolchain **Rust** (edition 2024 / stable)
- Bibliotecas gráficas/áudio do sistema (Linux: X11/Wayland, OpenGL, ALSA/JACK; Windows: MSVC — detalhes em [`nord-vst3/WINDOWS.md`](nord-vst3/WINDOWS.md))

### Build do bundle VST3 / CLAP

```bash
cd nord-vst3
cargo xtask bundle nord-vst3 --release
```

### Build do aplicativo standalone

```bash
cd nord-vst3
cargo build --release --features standalone --bin nord-standalone
```

### Apontar para sua pasta local de bibliotecas `.npno`

Defina a variável `NORD_NPNO_PATH` ou configure o arquivo `instrument.path` seguindo o modelo em [`nord-vst3/instrument.path.example`](nord-vst3/instrument.path.example). Mais detalhes em [`nord-vst3/README.md`](nord-vst3/README.md) e [`nord-vst3/WINDOWS.md`](nord-vst3/WINDOWS.md).

---

## Licença

[MIT](LICENSE)
