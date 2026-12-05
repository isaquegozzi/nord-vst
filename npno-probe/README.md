# NPNO Probe (prova de viabilidade)

Ferramenta local, offline e independente de hardware Nord que **lê metadados e decodifica uma gravação estéreo de piano** de um `.npno` informado pelo usuário. Usa `nord-format` 0.8.0 (BSD-3-Clause). Não contém samples nem implementa ainda um VST.

## Compilação

```sh
cd research/npno-probe
cargo build --release
```

Se o `cargo` estiver associado a um shim `mise` sem versão configurada, use a versão já instalada de Rust no PATH, sem alterar a configuração global:

```sh
export PATH="$HOME/.rustup/toolchains/stable-x86_64-unknown-linux-gnu/bin:$PATH"
cargo build --release
```

## Uso

```sh
./target/release/npno-probe inspect '../../Felt Upright XL 6.2.npno'
./target/release/npno-probe preview '../../Felt Upright XL 6.2.npno' 60 0 attack preview-c4-3s.wav
```

- `inspect` valida o checksum CBIN, lê as camadas, os bancos e decodifica o ataque mais forte da nota C4; pode usar perto de 200 MB de RAM para carregar o corpo inteiro durante a análise.
- `preview` faz o `mmap` do `.npno` e extrai apenas os primeiros três segundos de **uma gravação** em PCM estéreo de 16 bits, com sua frequência nativa de 35.002 Hz. Os valores são `nota MIDI`, `camada exata que o arquivo contém`, `attack|resonance|release`, `destino WAV`. A rota mmap não verifica o checksum: execute `inspect` antes, como procedimento de importação.
- Para a nota MIDI solicitada, o arquivo pode apontar para um *root* vizinho; o WAV contém a altura original gravada no *root*, sem transposição. Ainda não há curva de velocidade reproduzida, pedal, afinador, ressonância simpática, filtro ou efeito Nord.
- O `preview-c4-3s.wav` gerado é para **teste privado**; não é parte do código-fonte e é ignorado pelo `.gitignore`.

Para o resultado das medições e as decisões de arquitetura, ver `../VIABILIDADE_NPNO_VST.md`.

