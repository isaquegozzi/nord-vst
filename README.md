# Nord VST

Motor de áudio DSP e plugin **VST3 / CLAP + app standalone** escrito em **Rust** (`nih-plug` + `egui`) com arquitetura aberta de bancos de amostras (`SampleBank`) suportando **SoundFont 2 (`.sf2`)**, **SFZ (`.sfz`)** e **`.npno`** em DAWs no **Linux x64** e **Windows x64**.

**Stack:** Rust (edition 2024) · `nih-plug` (VST3/CLAP/Standalone) · `egui` · Pure-Rust SF2/SFZ + `nord-format` · DSP em tempo real com **zero alocações**

> **Aviso:** projeto independente e open-source de pesquisa em áudio e DSP, sem afiliação com a Clavia/Nord Keyboards. **Nenhum arquivo `.npno`, `.sf2`, `.sfz`, `.wav` ou sample de terceiros está incluído neste repositório** — você pode usar qualquer piano open-source gratuito (`.sf2` ou `.sfz`) ou suas próprias bibliotecas locais.

![Interface do Nord VST](docs/preview.png)

---

## Teste em 2 minutos com um SoundFont gratuito (open-source)

Você não precisa de nenhum arquivo proprietário para tocar o **Nord VST** agora mesmo. Basta baixar um SoundFont 2 (`.sf2`) open-source e apontar `NORD_BANK_PATH` para ele!

### 1. Obtenha um piano gratuito open-source (`.sf2` ou `.sfz`)

Escolha qualquer uma das opções gratuitas abaixo:

- **FluidR3 GM (`.sf2`, licença MIT — pronto em 1 comando no Linux, já traz 8 pianos/teclados GM nos slots A/B!):**
  - **Arch Linux:** `sudo pacman -S soundfont-fluid` → `/usr/share/soundfonts/FluidR3_GM.sf2`
  - **Debian / Ubuntu:** `sudo apt install fluid-soundfont-gm` → `/usr/share/sounds/sf2/FluidR3_GM.sf2`
  - **Windows / download direto:** baixe `FluidR3_GM.sf2` em [pianobooster/fluid-soundfont Releases](https://github.com/pianobooster/fluid-soundfont/releases)
- **Salamander Grand Piano (Yamaha C5 multi-velocity, licença CC-BY 3.0):**
  - Baixe a versão `.sf2` ou `.sfz` em [FreePats Acoustic Grand Piano](https://freepats.zenvoid.org/Piano/acoustic-grand-piano.html) ou no repositório [sfzinstruments/SalamanderGrandPiano](https://github.com/sfzinstruments/SalamanderGrandPiano) (use samples `.wav` para SFZ ou o pacote `.sf2`).

### 2. Baixe o binário pronto (GitHub Releases) ou compile em 1 comando

- **Opção A — Binário pré-compilado (Linux x64 / Windows x64):** baixe `Nord-Linux-x64.tar.gz` ou `Nord-Windows-x64.zip` na aba **Releases** do GitHub e verifique o checksum com `sha256sum -c SHA256SUMS.txt`.
- **Opção B — Compilar localmente:**

```bash
git clone https://github.com/isaquegozzi/nord-vst.git
cd nord-vst/nord-vst3
cargo build --release --features standalone --bin nord-standalone
```

### 3. Toque imediatamente (Standalone, DAW ou CLI)

**App Standalone (Linux):**

```bash
NORD_BANK_PATH="/usr/share/soundfonts/FluidR3_GM.sf2" \
  ./target/release/nord-standalone
```

**App Standalone (Windows PowerShell):**

```powershell
$env:NORD_BANK_PATH = "$env:USERPROFILE\Downloads\FluidR3_GM.sf2"
.\nord-standalone.exe
```

**Plugin VST3 / CLAP no seu DAW (REAPER, Ardour, Bitwig, FL Studio, etc.):**

1. Copie `Nord.vst3` para `~/.vst3/` (Linux) ou `C:\Program Files\Common Files\VST3\` (Windows), e opcionalmente `Nord.clap` para `~/.clap/` ou `C:\Program Files\Common Files\CLAP\`.
2. Salve o caminho absoluto do seu `.sf2`, `.sfz` ou `.npno` no arquivo de configuração:
   - **Linux:**
     ```bash
     mkdir -p "$HOME/.config/nord-vst3"
     printf '%s\n' "/usr/share/soundfonts/FluidR3_GM.sf2" > "$HOME/.config/nord-vst3/instrument.path"
     ```
   - **Windows (PowerShell):**
     ```powershell
     New-Item -ItemType Directory -Path "$env:APPDATA\Nord" -Force | Out-Null
     Set-Content -LiteralPath "$env:APPDATA\Nord\instrument.path" -Value "$env:USERPROFILE\Downloads\FluidR3_GM.sf2" -Encoding UTF8
     ```
3. Abra o DAW, faça *Re-scan*, insira **Nord** em uma faixa MIDI e toque!
   - Com um SoundFont GM (como `FluidR3_GM.sf2`), o plugin detecta automaticamente os **8 presets de teclado/piano** nos botões dos **Racks A e B** (ex.: Acoustic Grand, Bright Acoustic, Electric Grand, Honky-Tonk, Electric Piano 1/2, Harpsichord, Clavi) — você já pode ligar o **Rack B** para somar Piano + EP em paralelo!
   - Com uma pasta contendo vários arquivos `.sf2` / `.sfz`, aponte `NORD_BANK_DIR=/caminho/da/pasta` para carregar até 8 bibliotecas diretamente pelos botões dos racks.

**Render rápido em linha de comando (sem abrir DAW):**

```bash
cd nord-engine
cargo run --release --bin nord-render -- /usr/share/soundfonts/FluidR3_GM.sf2 demo.wav
```

---

## Principais recursos

- **Abstração aberta de bancos de amostras (`SampleBank` trait em `nord-engine`):**
  - **SoundFont 2 (`.sf2`):** parser nativo em Rust puro (sem dependências externas nem `unsafe`), com suporte a seleção de preset (`NORD_SF2_PRESET="banco:programa"`), pareamento automático de samples estéreo L/R, camadas de velocity, pan/atenuação/afinação, loops nativos com envelope de decay/release e descoberta automática de presets nos 8 slots da GUI.
  - **SFZ (`.sfz`):** parser em Rust puro com `<control>` (`default_path`, `note_offset`), herança `<global>` / `<master>` / `<group>` / `<region>`, `#define`, `#include` relativo seguro, nomes de notas (`c4`, `F#3`, `eb2`), caminhos com espaços, loops, WAV 8/16/24/32-bit PCM & float32 (`hound`) e `trigger=release` para amostras reais de soltura de tecla.
  - **NPNO (`.npno`):** compatibilidade 100% preservada com bibliotecas `.npno` locais do usuário (reconstrução PCM bit-exata via `nord-format`, bancos Attack/Resonance/Release, ganho nativo de cabeçalho e Soft acústico por camadas).
- **Motor DSP em tempo real (`nord-engine`) com zero alocações no áudio:**
  - Interpolador **sinc Blackman 32-taps / 1024 fases** com cutoff antialias contínuo por razão de pitch.
  - **Piano Timbre (`Off / Soft / Mid / Bright`)** com coeficientes biquad pré-computados e crossfade livre de cliques; modo **Soft acústico por samples** (também ativo em SF2/SFZ multi-velocity) ou EQ clássico.
  - **Dynamic Compression (`Off / 1 / 2 / 3`)**, **Long Sustain** (análise offline de loop faseado), e **Sympathetic Resonance** modal experimental (0–100%).
  - **Auditoria automatizada de zero alocações no thread de áudio:** testes de integração (`rt_no_alloc`) com `#[global_allocator]` instrumentado comprovam **0 alocações, 0 desalocações e 0 realocações** durante `process()`, troca de timbre, pedais, sobrecarga de vozes e *hot-swap* de bancos entre blocos.
- **Dois racks independentes (Layer A + B) + PAD Rack (`nord-vst3`):**
  - Soma dois pianos independentes em paralelo com faders de volume suavizados (12 ms), carregamento assíncrono em thread dedicada e descarte de motores antigos fora do callback de áudio.
  - Expressividade MIDI completa: sustain contínuo (`CC64` com meio-pedal), sostenuto (`CC66`), pedal suave (`CC67`), choke, calibração linear de velocity e monitor MIDI em tempo real.
  - Interface nativa em `egui` (1120×780) com parâmetros automatizáveis estáveis no DAW.

---

## Estrutura do repositório

```text
.
├── .github/workflows/
│   ├── ci.yml         # Testes DSP, prova zero-alloc, clippy -D warnings e build Linux/Windows x64
│   └── release.yml    # Release automática (tags v*): bundles VST3, CLAP, Standalone + SHA-256
├── nord-engine/       # Motor DSP em Rust (SampleBank trait, SF2, SFZ, NPNO, sinc, timbre, sustain, ressonância)
│   └── tests/         # Testes reproduzíveis com sinais sintéticos + auditoria zero-alloc RT
├── nord-vst3/         # Plugin VST3/CLAP + standalone (nih-plug + egui), xtask e scripts Linux/Windows
│   └── tests/         # Auditoria zero-alloc RT do callback de processo Dual Rack + hot-swap
├── npno-probe/        # CLI para inspecionar metadados e amostras de arquivos .npno
└── docs/              # Prévia visual da interface
```

---

## Configuração de variáveis de ambiente

| Variável | Função |
| --- | --- |
| `NORD_BANK_PATH` | Caminho absoluto de um arquivo `.sf2`, `.sfz` ou `.npno` (prioridade máxima). |
| `NORD_BANK_DIR` | Pasta absoluta contendo bancos `.sf2`, `.sfz` ou `.npno` (popula até 8 slots). |
| `NORD_SF2_PRESET` | Preset opcional para `.sf2` no formato `banco:programa` ou `programa` (ex.: `0:4` = Electric Piano 1; padrão: `0:0` Acoustic Grand). |
| `NORD_NPNO_PATH` / `NORD_NPNO_DIR` | Aliases legados 100% compatíveis para bibliotecas `.npno` (menor prioridade que `NORD_BANK_*`). |
| `NORD_SAFE_MODE` | `1` ativa carregamento assíncrono e editor genérico do host em laptops com pouca RAM/GPU antiga; `0` força modo normal. |

Quando nenhuma variável de ambiente estiver definida, o plugin lê o caminho absoluto gravado em `~/.config/nord-vst3/instrument.path` (Linux) ou `%APPDATA%\Nord\instrument.path` (Windows), seguindo o formato de [`nord-vst3/instrument.path.example`](nord-vst3/instrument.path.example).

---

## Como compilar e validar

### Pré-requisitos

- Toolchain **Rust** estável (edition 2024; `rustc >= 1.99`)
- **Linux:** X11/XCB, OpenGL, ALSA e JACK dev libs (`libasound2-dev libjack-jackd2-dev libgl1-mesa-dev libx11-dev libx11-xcb-dev libxcursor-dev libxext-dev libxfixes-dev libxi-dev libxinerama-dev libxrandr-dev libxrender-dev libxcb1-dev libxcb-dri2-0-dev libxcb-icccm4-dev libxcb-xfixes0-dev pkg-config`)
- **Windows:** Visual Studio Build Tools com *Desktop development with C++* (MSVC) — detalhes em [`nord-vst3/WINDOWS.md`](nord-vst3/WINDOWS.md)

### Testes DSP, auditoria zero-alloc e Clippy

Todos os testes principais usam **sinais sintéticos em memória** e rodam sem nenhum arquivo externo:

```bash
# Motor DSP + parsers SF2/SFZ + testes sintéticos + prova RT zero-alloc
cd nord-engine && cargo test && cargo clippy --all-targets -- -D warnings

# Plugin VST3/CLAP + standalone + prova RT zero-alloc Dual Rack
cd ../nord-vst3 && cargo test && cargo clippy --all-targets -- -D warnings
cargo clippy --features standalone --all-targets -- -D warnings

# CLI npno-probe
cd ../npno-probe && cargo test && cargo clippy --all-targets -- -D warnings
```

### Build dos bundles VST3, CLAP e Standalone

```bash
cd nord-vst3
cargo xtask bundle nord-vst3 --release
cargo build --release --features standalone --bin nord-standalone
```

Os bundles gerados ficam em `nord-vst3/target/bundled/` (`nord-vst3.vst3` e `nord-vst3.clap`) e o aplicativo standalone em `nord-vst3/target/release/nord-standalone`.

### CI e Releases automáticas

- **CI (`.github/workflows/ci.yml`):** valida em cada push/PR no Linux x64 e Windows x64 a ausência de samples rastreados no git, todos os testes DSP/zero-alloc, `cargo clippy --all-targets -- -D warnings` e o build completo dos bundles VST3, CLAP e standalone.
- **Release (`.github/workflows/release.yml`):** ao criar e enviar uma tag `v*` (ex.: `git tag v0.2.0 && git push origin v0.2.0`), o GitHub Actions compila e publica automaticamente `Nord-Linux-x64.tar.gz`, `Nord-Windows-x64.zip` e `SHA256SUMS.txt`.

---

## Licença

[MIT](LICENSE) — observe que os bindings VST3 usados internamente pelo `nih-plug` seguem licença GPLv3 ao distribuir binários VST3 (enquanto o formato CLAP e o código-fonte deste repositório são MIT/ISC).
