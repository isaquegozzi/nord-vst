# Nord VST3 no Windows x64

Esta é a compilação de pesquisa independente do plugin **Nord**, destinada ao REAPER no Windows 10/11 **64-bit**. Ela oferece dois racks de piano e um rack PAD independente, com limites de notas MIDI LOW/HIGH aplicados somente ao PAD. Os plugins carregam bibliotecas NPNO e PAD fornecidas pelo próprio usuário em pastas externas. O nome público é `Nord`; os identificadores internos VST3/CLAP e parâmetros salvos continuam definidos pelo código original.

## Compilar com Rust/MSVC

Pré-requisitos: Windows x64, Visual Studio Build Tools com **Desktop development with C++** (linker MSVC e Windows SDK), Git, e `rustup` com o Rust estável **1.99.0**. Esta versão é necessária para as APIs atômicas usadas pelo plugin. Na estação Windows, abra o **Developer PowerShell for VS 2022** ou PowerShell com os Build Tools acessíveis:

```powershell
rustup toolchain install 1.99.0-x86_64-pc-windows-msvc
rustup default 1.99.0-x86_64-pc-windows-msvc
cd .\research\nord-vst3
cargo test --locked --lib
.\scripts\build-windows.ps1
```

O script exige host `x86_64-pc-windows-msvc` e executa `cargo xtask bundle nord-vst3 --release`, usando a versão do NIH-plug fixada em `Cargo.toml`/`Cargo.lock`. Ele verifica a assinatura PE e a arquitetura AMD64 dos módulos compilados, cria `target/windows-msvc/package/Nord-Windows-x64.zip`, verifica os caminhos dentro do ZIP e informa o SHA-256. O diretório `target/windows-msvc/` é separado do build Linux `target/`.

O NIH-plug gera `target/windows-msvc/bundled/nord-vst3.vst3/Contents/x86_64-win/nord-vst3.vst3` (arquivo binário com extensão `.vst3`, não uma DLL avulsa). O pacote publicado contém:

```text
Nord-Windows-x64.zip
├── Nord.vst3/
│   └── Contents/
│       └── x86_64-win/
│           └── Nord.vst3
└── Nord.clap                  (quando o NIH-plug exportar CLAP)
```

O nome do diretório externo e o nome do módulo interno são adaptados para `Nord.vst3` durante o empacotamento, mantendo os **mesmos bytes de código** e a estrutura necessária ao carregamento pelo host. O CLAP também recebe somente um nome de arquivo novo. Não há conversão de Linux `.so` para `.dll` nem criação de binários fictícios. O GitHub Actions em `.github/workflows/windows-vst3.yml` oferece execução manual e execução em push quando os arquivos de plugin, motor ou workflow mudam; o ZIP é disponibilizado como artefato `Nord-Windows-x64` quando o job Windows conclui com sucesso.

## Compilação cruzada Linux → Windows x64 (DLL verdadeira)

Também é possível gerar os módulos PE/AMD64 em Linux usando Rust 1.99.0, `x86_64-pc-windows-msvc`, `clang-cl`, `lld-link` do próprio Rust e `cargo-xwin`, que obtém automaticamente o Windows SDK/MSVC CRT. Execute a partir da pasta `research/nord-vst3`:

```bash
rustup target add x86_64-pc-windows-msvc
cargo install cargo-xwin --locked
bash scripts/windows-build-linux.sh
```

O build gera `target/windows-msvc/x86_64-pc-windows-msvc/release/nord_vst3.dll`, um **PE x64 compilado para Windows**, não uma biblioteca ELF renomeada. O script verifica o cabeçalho PE, arquitetura AMD64 e, quando `llvm-readobj` existe, as duas exportações `GetPluginFactory` (VST3) e `clap_entry` (CLAP). A ferramenta `cargo-xwin` e os arquivos do MSVC CRT/SDK precisam de acesso à internet na primeira execução. Esse build cria apenas o binário para revisão; não publica ZIP e não copia conteúdo ao pendrive.

Quando as cinco conversões SF2 → SFZ/WAV estiverem integradas e seus testes tiverem passado, o mantenedor pode gerar um **pacote privado** com a árvore `Samples/PAD` separada das pastas dos plugins:

```bash
python3 scripts/windows-package-linux.py \
  --pad-root ../pad-samples \
  --output-dir target/windows-msvc/package \
  --confirmed-sf2-tested
```

O `--pad-root` indica `research/pad-samples`, contendo os NSMP4 em `nord-user/`, Fantasia Premium/Classic em `bells-sf2/` e os três novos bancos convertidos `sf2-extra/Ambiance-1-Pad.sfz`, `sf2-extra/Nord-Black-Upright.sfz`, `sf2-extra/Hammond-Organ.sfz`. Cada SFZ referencia WAVs relativos de sua própria pasta `samples/`. O empacotador copia esses dois subdiretórios para `Samples/PAD`, recusa SFZ incompleto e não empacota arquivos `.sf2` originais. O comando cria `Nord-Windows-x64-Fantasia.zip` e um arquivo SHA-256 no destino escolhido (`dist/windows-x64/` por padrão). O ZIP inclui `Nord.vst3`, `Nord.clap`, `Samples/PAD`, os inicializadores e diagnóstico Windows, `INSTALAR-NO-WINDOWS.txt` e esta documentação; não inclui NPNO nem módulos Linux `.so`. **Só execute o empacotamento depois da confirmação da conversão, integração e testes dos cinco bancos SF2.**

## Instalação no REAPER para Windows

Extraia o ZIP e copie a **pasta inteira** `Nord.vst3` (com `Contents` dentro) para:

```text
C:\Program Files\Common Files\VST3\Nord.vst3
```

Esse destino normalmente exige permissão de administrador. Como alternativa, copie `Nord.vst3` para uma pasta sua e adicione a **pasta pai** em **REAPER → Options → Preferences → Plug-ins → VST → VST plug-in paths**. Execute **Re-scan** em seguida. Se o ZIP incluir `Nord.clap`, você também pode instalá-lo no diretório CLAP que seu host procura (por exemplo, `C:\Program Files\Common Files\CLAP`). Use o REAPER 64-bit. O painel do plugin deve aparecer como **Nord**, com dois racks de piano, um rack PAD e Master Gain.

## Instalar os samples PAD externos (Warm, Super M e cinco bancos SF2 convertidos)

Do ZIP privado, extraia **a pasta `Samples/PAD` inteira** para `%APPDATA%\Nord\Pads`, com as seguintes entradas relativas:

```text
%APPDATA%\Nord\Pads\
├── Warm Pad 1_NLA1 CL 4.1.nsmp4
├── Super M Pad_CL 4.1.nsmp4
├── bells-sf2\
│   ├── Fantasia-Bells-Premium.sfz
│   ├── Fantasia-Bells-Classic.sfz
│   └── samples\
│       ├── Premium\   (arquivos .wav)
│       └── Classic\   (arquivos .wav)
└── sf2-extra\
    ├── Ambiance-1-Pad.sfz
    ├── Nord-Black-Upright.sfz
    ├── Hammond-Organ.sfz
    └── samples\   (arquivos .wav associados)
```

Abra o PowerShell e salve a variável `NORD_PAD_DIR` no escopo do usuário:

```powershell
$pads = Join-Path $env:APPDATA 'Nord\Pads'
[Environment]::SetEnvironmentVariable('NORD_PAD_DIR', $pads, 'User')
```

Feche e abra novamente o REAPER depois de definir a variável. Os cinco bancos SF2 são carregados como **SFZ/WAV**: Fantasia Premium, Fantasia Classic, Ambiance 1 Pad, Nord Black Upright e Hammond Organ. Não é necessário instalar leitor SF2 no Windows. O par LOW/HIGH restringe somente as notas recebidas pelo PAD; ambas as camadas de piano continuam recebendo o teclado inteiro.

## Bibliotecas NPNO locais (obrigatório para ouvir áudio)

Mantenha todos os `.npno` adquiridos/fornecidos **fora da pasta VST3**, na mesma pasta do seu computador. Um local possível é `%APPDATA%\Nord\NPNO` (ex.: `C:\Users\...\AppData\Roaming\Nord\NPNO`). Há duas formas de encontrar essa pasta: configurar as variáveis de ambiente ou criar `%APPDATA%\Nord\instrument.path`, contendo o **caminho absoluto de um arquivo `.npno`**. O plugin lê esse arquivo de configuração automaticamente quando `NORD_NPNO_PATH` não estiver definido; a partir do arquivo, encontra a pasta das demais bibliotecas. Os nomes esperados são:

| Acústicos | Elétricos |
| --- | --- |
| `Astoria Grand XL 6.1.npno` | `EP8 Nefertiti XL 6.2.npno` |
| `Royal Grand 3D XL 6.1.npno` | `DX7 FullTines Lrg 6.0.npno` |
| `Soft Grand XL 6.2.npno` | |
| `Felt Upright XL 6.2.npno` | |
| `Black Upright Lrg 6.1.npno` | |
| `Italian Grand XL 6.1.npno` | |

Exemplo de sessão do PowerShell, **antes de abrir o REAPER**:

```powershell
$samples = Join-Path $env:APPDATA 'Nord\NPNO'
$env:NORD_NPNO_DIR = $samples
$env:NORD_NPNO_PATH = Join-Path $samples 'Felt Upright XL 6.2.npno'
& 'C:\Program Files\REAPER (x64)\reaper.exe'
```

Caso seu REAPER esteja instalado em outro caminho, ajuste a última linha. Para usar as mesmas variáveis em futuras sessões do Windows, grave-as no escopo do **usuário**, depois feche e reabra totalmente o REAPER (incluindo instâncias já em execução):

```powershell
[Environment]::SetEnvironmentVariable('NORD_NPNO_DIR', $samples, 'User')
[Environment]::SetEnvironmentVariable('NORD_NPNO_PATH', (Join-Path $samples 'Felt Upright XL 6.2.npno'), 'User')
```

Se preferir configurar sem variáveis de ambiente, crie o arquivo de configuração do Windows **antes de abrir o REAPER** (deixe `NORD_NPNO_DIR` e `NORD_NPNO_PATH` indefinidos):

```powershell
$samples = Join-Path $env:APPDATA 'Nord\NPNO'
$config = Join-Path $env:APPDATA 'Nord'
New-Item -ItemType Directory -Path $config -Force | Out-Null
Set-Content -LiteralPath (Join-Path $config 'instrument.path') -Value (Join-Path $samples 'Felt Upright XL 6.2.npno') -Encoding UTF8
```

O conteúdo será uma única linha como `D:\Pianos\Nord\Felt Upright XL 6.2.npno` se seus pianos estiverem em `D:\Pianos\Nord`. A busca do **diretório das bibliotecas** segue a prioridade `NORD_NPNO_DIR` (pasta absoluta) → pasta de `NORD_NPNO_PATH` (arquivo absoluto) → pasta indicada por `%APPDATA%\Nord\instrument.path` (arquivo absoluto). A seleção inicial é obtida de `NORD_NPNO_PATH` ou de `instrument.path`, com **Felt Upright** como padrão quando o nome não for reconhecido. Somente no Linux o arquivo fallback fica em `~/.config/nord-vst3/instrument.path` (ou sob `XDG_CONFIG_HOME`).

## Teste manual de interface, MIDI e áudio

1. Com as variáveis definidas e as bibliotecas presentes, abra o REAPER x64 e insira o VST3i **Nord** em uma faixa. Selecione o arquivo MIDI ou arme a entrada do controlador e ative monitoramento.
2. Confirme que o painel abre por completo, que o controle **Master Gain** altera o volume e que os racks carregados passam de **Carregando** para **Pronto para tocar**.
3. Ative os racks de piano A e B com instrumentos distintos. Toque C4 (nota MIDI **60**), depois acordes e Note Off, testando os faders independentes e a saída estéreo L/R. Observe que grandes acordes podem ultrapassar 0 dBFS.
4. Ative o PAD Rack, selecione Warm, Super M, Fantasia **Premium/Classic**, Ambiance 1 Pad, Nord Black Upright e Hammond Organ. Ajuste `NORD_PAD_DIR` se os samples não forem encontrados. Posicione LOW=60 e HIGH=72 e toque MIDI 59, 60, 72, 73: apenas o PAD deve ser silenciado fora de 60–72; os pianos continuam tocando. Teste Attack, Release e Volume do PAD.
5. Teste o sustain **CC64** com valores 0, 63, 64 e 127 e alterne os pianos, aguardando o status **Pronto para tocar**. Confirme também se `Soft`, `Mid`, `Bright` e ressonância opcionais respondem sem ruídos anormais.
6. Salve, feche e reabra um projeto REAPER com escolhas de piano, PAD, Master Gain, faixa MIDI LOW/HIGH e automação, verificando a restauração. Se a interface aparecer pequena ou cortada, teste redimensionar a janela FX do host.

## Toshiba IS1412 / Windows com 2–3 GiB de RAM: modo seguro e diagnóstico

Quando o conteúdo for copiado ao pendrive, mantenha `Abrir-REAPER-Nord.ps1`, `Abrir-REAPER-Nord.cmd`, `ABRIR-REAPER-NORD-MODO-SEGURO.cmd`, `Diagnosticar-Nord.ps1`, `Diagnosticar-Nord.cmd` e `Samples/` na **mesma pasta raiz**. As bibliotecas `.npno` pessoais ficam em `Samples/NPNO/` e os PADs convertidos em `Samples/PAD/`. Os `.npno` não entram no ZIP privado e devem ser copiados separadamente. Consulte `LEIA-ME-PENDRIVE.txt` para instalação detalhada.

1. Feche o REAPER completamente. Abra `ABRIR-REAPER-NORD-MODO-SEGURO.cmd`: ele define `NORD_SAFE_MODE=1` apenas para o REAPER lançado, além de `NORD_NPNO_DIR`, `NORD_PAD_DIR` e `NORD_NPNO_PATH`. Não altera variáveis globais do Windows. O modo seguro reduz o custo de ativação e a interface customizada segundo a implementação correspondente do plugin.
2. Para **projeto novo**, o launcher escolhe DX7 FullTines (NPNO pequeno) quando encontra menos de 4 GiB de RAM, ou no modo seguro. Se DX7 não estiver presente, procura EP8, Black e Felt, nessa ordem. Projetos REAPER já salvos restauram sua seleção anterior; comece com um único rack de piano e ative PAD depois de o piano estar pronto.
3. Se o REAPER fechar ao adicionar o Nord, execute `Diagnosticar-Nord.cmd`. Ele cria `Diagnostico-Nord-REAPER.txt` ao lado do script, listando versão do Windows, RAM livre, CPU/modelo e arquitetura, presença/tamanho dos bancos conhecidos e até dez eventos recentes de falha do REAPER (IDs 1000, 1001, 1002) com módulo e código de exceção. Não coleta nomes de usuário, serial, IP, caminhos absolutos, nomes de projeto ou MIDI.
4. O código `0xc000001d` pode indicar instrução de CPU incompatível; `0xc0000005` tem múltiplas causas; falhas de memória podem surgir com dois racks ou bancos grandes. O diagnóstico não garante a origem do crash. Se não encontrar eventos, abra **Visualizador de Eventos → Logs do Windows → Aplicativo** e examine o evento **Application Error 1000** no horário da falha.

O alvo Rust `x86_64-pc-windows-msvc` foi escolhido pela compatibilidade com Windows 64-bit; não configure `RUSTFLAGS` com `target-cpu=native`, `+avx` ou `+sse4` para o build destinado ao Pentium Dual-Core antigo. Confirme que o REAPER instalado também é de 64 bits. Um binário PE AMD64 válido por si só não prova funcionamento no Windows nem disponibilidade de runtime MSVC, decodificação dos samples, CPU ou RAM suficiente. Na ausência de testes reais na máquina Windows, a causa exata da falha permanece indeterminada.

O build local Linux atual **não comprova funcionamento em Windows**. O CI Windows valida compilação, testes Rust, formato PE/AMD64 e a estrutura do ZIP; a abertura real da interface, MIDI e áudio requer o teste manual no REAPER com bibliotecas NPNO locais. A distribuição VST3 exige avaliar os termos GPLv3 dos bindings VST3 utilizados pelo NIH-plug; este pacote permanece indicado para pesquisa e uso privado.
