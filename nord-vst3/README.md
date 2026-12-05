# Nord PCM Research — VST3 e CLAP (Linux e Windows x64)

**Windows 10/11 x64:** consulte [WINDOWS.md](WINDOWS.md) para compilação nativa MSVC, workflow de CI, instalação de `Nord.vst3` no REAPER e configuração das bibliotecas NPNO. Os comandos de instalação e os atalhos do REAPER apresentados abaixo continuam sendo específicos do Linux.

## Revisão de 22/10: nome Nord, editor amplo e novas correções

O nome visual do plugin agora é **Nord**, conservando VST3_CLASS_ID e CLAP_ID para que projetos salvos permaneçam associados. A interface usa um painel vermelho amplo **1120×780**, responsivo, com faders reais de volume Master, velocity MIDI e ressonância, botões por seção e biblioteca de 8 pianos. O tamanho antigo salvo de 505×330/505×825 é migrado automaticamente apenas para o editor, mantendo ajustes de áudio. Ressonância modal experimental mais discreta; Soft acústico mais uniforme por tecla e mais expressivo ao reduzir saltos de layer. Veja `../NORD_AUDIO_VISUAL_REVISION_20261022.md` e captura `../qa/nord-ui-clean.png`.

## Dois racks de piano (Layer A + B)

A interface agora apresenta **RACK A (PRIMARY)** e **RACK B (LAYER)**, cada um com seus próprios 8 botões de biblioteca e um fader metálico **Volume 0–100%**. O Rack B possui ON/OFF; começa desligado para que projetos antigos mantenham exatamente um piano, sem decodificação extra de samples. Ao ligar B, o carregamento ocorre fora do callback de áudio, e a primeira biblioteca selecionada passa a tocar assim que estiver pronta. Os dois racks recebem as mesmas notas e pedais MIDI, com polifonia e vozes independentes, e seus sinais estéreo são somados antes do controle Master. A troca de biblioteca de um rack conserva o piano do outro.

Os parâmetros novos e automatizáveis são `pianob` (IDs 0–7, padrão Royal), `rackavol` (0–100, padrão 100), `rackbvol` (0–100, padrão 75) e `rackbon` (0/1, padrão OFF). O volume de cada rack usa ganho linear, com transições de cerca de 12ms para evitar estalos no fader. Os parâmetros e IDs anteriores, incluindo `piano` (0–5), `electric` e `outgain`, permanecem iguais, assim como o VST3_CLASS_ID e o CLAP_ID. O timbre, os controles de pedal, a compressão dinâmica, o sustain estendido e a ressonância são ajustes compartilhados pelos dois racks nesta versão. Dois sons fortes simultâneos podem exceder 0 dBFS: regule os faders de cada rack ou o Master conforme o mix.

Para executar um teste real de áudio estéreo independente com EP8 e DX7, forneça a pasta das bibliotecas:

```sh
cd research/nord-vst3
NORD_TEST_LAYER_DIR="$(cd ../.. && pwd)" cargo test --lib optional_real_layer_uses_two_independent_piano_engines_and_mixes_samples
```


## Novo Soft de amostras e migração de projetos

Na seção 02 PIANO TIMBRE, **Soft + SAMPLES (NOVO)** escolhe uma gravação NPNO de ataque mais macio para a mesma MIDI velocity. **EQ (CLÁSSICO)** mantém o Soft anterior por shelf filters. EP8/DX7 conservam Soft EQ. Parâmetro de host novo **softalgo** default 1 (novas instâncias), mas projetos antigos sem o parâmetro abrem em 0 para preservar o som e automação antigos. Os IDs originais permanecem intactos; o REAPER em uso não é fechado. Medições e evidências: ../NORD_SOFT_TIMBRE_IMPLEMENTATION_2026.md.


## Volume de fábrica NPNO e Dynamic Compression (nova etapa)

Foi identificado e corrigido o ganho do cabeçalho da biblioteca NPNO (em décimos de dB), antes ausente na reprodução. Na seção **03 SAÍDA** da interface há `Ganho original da biblioteca NPNO: ON / OFF`, controlado pelo novo parâmetro host `ngain`. ON aplica de +2,9 a +10dB conforme cada NPNO; OFF recupera o nível do motor anterior. **Uma instância nova inicia ON; projetos salvos anteriormente sem `ngain` restauram OFF** para conservar a mixagem/automação antiga até a pessoa decidir ativá-lo. O antigo `outgain` permanece independente e com valor salvo, inclusive −4dB.

O botão **DYNAMIC COMPRESSION OFF/1/2/3**, parâmetro `dyncomp`, eleva a amplitude de ataques MIDI suaves sem trocar a camada de velocity ou usar compressor tradicional. OFF (padrão) preserva dinâmica linear anterior; os níveis têm curva experimental monotônica e não afirmam os coeficientes do firmware Nord. Não existe Touch Heavy/Medium/Light. Em acordes fortes e ganho NPNO ON o usuário deve observar clipping no REAPER, especialmente Felt/Soft, pois o motor não utiliza limiter oculto. Veja `../PIANO_ENGINE_DEEP_DIVE_2026.md`.


## Novos controles MIDI expressivos e resampling

O motor agora recebe o valor **contínuo** de sustain CC64: de 0 a 63, o damper ganha mais tempo de cauda conforme a posição; de 64 a 127, sustenta normalmente até o pedal subir. O **CC66** implementa sostenuto, segurando somente as notas já pressionadas quando o pedal é acionado. O **CC67** simula pedal suave enviando ataques novos para as camadas de amostra existentes correspondentes a aproximadamente 80% da velocity. São recursos disponíveis diretamente via MIDI/automação do DAW, sem necessidade de novos parâmetros do plugin e sem alterar a escala de parâmetros dos projetos antigos.

O interpolador sinc agora varia continuamente o filtro antialias de acordo com a afinação, eliminando saltos espectrais do algoritmo anterior. Timbre OFF, Sympathetic Resonance 0% e CC64/66/67 sem pressionar mantêm o comportamento seco anterior. Meio pedal e pedal suave são aproximações musicais; equivalência ao Nord exigirá comparação de áudio/MIDI com o hardware. Os oito bancos `.npno` continuam originais.


Instrumento de **pesquisa privado e não oficial**, que recebe MIDI do DAW e produz áudio PCM estéreo pelo `nord-engine` do diretório irmão. Nenhum arquivo `.npno` ou sample de terceiros está dentro do código-fonte, `.so` ou dos bundles.

O foco atual é validar áudio, eventos MIDI e fidelidade do motor. A documentação de comportamento do Nord físico ainda é incompleta: a curva de escolha das camadas de dinâmica, o pedal, `trim`, `decay`, ganho interno e amortecedores dependem de medição empírica. O motor contém parâmetros experimentais descritos em `../nord-engine/README.md`.

## Modo DRY, Piano Timbre e ressonância simpática opcional

O motor `nord-engine` reproduz o PCM `.npno` decodificado e seleciona as camadas com base na velocity MIDI. A amplitude de ataque relacionada à velocity é **linear e neutra: velocity / 127,0**. **Não existe modo Touch, nem Heavy, Medium, Light ou qualquer curva de resposta de teclado selecionável.** O wrapper apenas permite calibrar linearmente a faixa física de entrada MIDI antes de enviá-la ao motor. Ao produzir a taxa de amostragem pedida pelo host, utiliza interpolação sinc com tratamento anti-alias para transposição, necessária para reprodução/pitch na taxa correta. Com **Piano Timbre OFF** e **Sympathetic Resonance 0%** (ambos padrões), o caminho PCM continua seco, sem EQ tonal, ressonância sintética, compressor, limiter, reverb, loops artificiais, crossfades, fades de note-off, envelopes inventados ou decay sintético. Cada nota toca a gravação correspondente até o fim de seu PCM, a menos que receba Note Off, troca de piano, novo ataque da mesma tecla ou All Notes Off. A soltura pode tocar o **sample de release original** contido no `.npno`; nenhum novo fade é sintetizado para suavizar a transição. Os `.npno` originais não são alterados.

O wrapper mantém o **Master Gain como controle explícito opcional do usuário**, com padrão **0 dB = ganho unitário (1,0×)**. Seu suavizador de 15 ms atua **somente quando o parâmetro de ganho muda**; não adiciona envelopes às notas. O Timbre opcional atua **sobre a cor espectral**, sem substituir o comportamento linear de velocity. Valores altos e acordes densos **podem ultrapassar 0 dBFS e clipar**, pois não há limiter; transições de Note Off/retrigger também podem produzir cliques sem fades artificiais.

**Atenção ao REAPER:** projetos antigos podem conservar **Master Gain −4 dB**, pois este parâmetro mantém seu ID `outgain` e valor salvo. Ajuste-o manualmente para **0 dB** se desejar ganho unitário. O antigo parâmetro `touch` **deixou de existir e não é exportado**: valores Heavy/Medium/Light anteriormente salvos são ignorados, sem aplicação de qualquer modo Touch. Os parâmetros `piano`, `outgain`, `velmin`, `velmax`, `timbre` e `symres` conservam seus IDs, e os seis pianos anteriores mantêm os índices 0–5. O novo parâmetro `electric` inicia em **0 em novas instâncias acústicas**, ou em 1/2 quando o launcher apontar explicitamente para EP8/DX7. Ao restaurar um projeto antigo com o parâmetro `piano` salvo, a migração de estado força **`electric=0` somente se o valor ainda não estiver salvo**, preservando a seleção histórica mesmo que o launcher atual aponte para EP8/DX7. `timbre` continua **OFF=0** quando ausente dos projetos antigos e `symres` inicia em **0%** nas novas instâncias e projetos que ainda não o possuam. O REAPER já aberto pode continuar usando a versão anterior do binário carregada na memória até recarregar o plugin/host; não encerre a sessão para atualizar o arquivo no disco.

## Dependências

Rust estável, Git e acesso à internet na primeira compilação. `nih_plug` e `nih_plug_xtask` vêm do commit fixado `de421011f41a6d10fc8c7a6084e4f4dee0143683` de [NIH-plug](https://github.com/robbert-vdh/nih-plug); o motor Rust vem de `../nord-engine`. O `cargo` do sistema local usa um shim `mise` que pode não ter versão selecionada. Nesse caso, use a instalação Rust já existente, sem modificar o sistema:

```sh
cd research/nord-vst3
export PATH="$HOME/.rustup/toolchains/stable-x86_64-unknown-linux-gnu/bin:$PATH"
cargo test --lib
cargo xtask bundle nord-vst3 --release
```

O empacotador NIH gera os bundles em `target/bundled/` e o arquivo compilado em `target/release/`. Para checagem básica sem instalar no DAW:

```sh
find target/bundled -maxdepth 4 -type f -o -type l
```

## Seleção do piano dentro do VST3i

### PAD RACK — Warm Pad 1, Super M Pad e Fantasia Bells

O editor agora tem um terceiro rack de samples, independente dos racks de
piano A e B. Os controles persistentes/automatizáveis são PAD ON/OFF (id padon,
padrão OFF), seleção (padkind: 0=Warm Pad 1, 1=Super M Pad e 2=Fantasia Bells), volume
(padvol: 0–100, padrão 38), attack (padattack: 0–4 s) e release
(padrelease: 0,05–8 s). Cada Note On/Off e CC64 do teclado é enviado ao pad
quando ativado, junto aos pianos. O PAD recebe o Master Gain uma vez; volume
próprio e transição de ganho em aproximadamente 12 ms são independentes.
Os projetos salvos antes desses novos parâmetros continuam com PAD desligado.

O PAD oferece limites independentes de teclado LOW NOTE (`padlow`, padrão
MIDI 0/C-1) e HIGH NOTE (`padhigh`, padrão MIDI 127/G9). Exemplo: escolher
LOW=C4/MIDI 60 e HIGH=C6/MIDI 84 faz o PAD tocar apenas entre C4 e C6,
inclusive. O piano A/B **não sofre nenhum filtro**: continuam em toda a sua
extensão. Mesmo ao alterar o intervalo enquanto há uma nota sustentada,
NoteOff, Choke e CC64 continuam chegando ao PAD para não deixar vozes presas.
Caso LOW fique acima de HIGH, o DSP interpreta como intervalo invertido e
ordena os dois limites, sem perder sons inesperadamente.

Os **Fantasia Bells** são os bancos SoundFont SF2 disponibilizados pelo usuário
e convertidos em SFZ com amostras WAV para reprodução por nosso sampler:
**Premium** (original `Fantasia Bells.sf2`, 111,8 MB, 8 instrumentos e 4 camadas
de velocity) e **Classic** (original `Fantasia Bells (1).sf2`, 28,5 MB, zonas
estéreo). Os arquivos `(1)` e `(2)` são duplicatas idênticas, por isso o
Classic só precisa ser convertido uma vez. A escolha entre Premium e Classic
fica no parâmetro host `bellmode` (0/1), mantendo a faixa histórica 0..2 de
`padkind` e a compatibilidade da automação dos pads antigos. Ambos usam os
mesmos controles do PAD, inclusive LOW/HIGH, sem restringir os pianos.
As bibliotecas de samples são pessoais, externas ao binário do plugin; confira
direitos de distribuição antes de publicar arquivos de terceiros. O antigo
**FreePats Tubular Bells** foi removido a pedido do usuário.

Outros bancos SoundFont fornecidos pelo usuário estão disponíveis no seletor
do mesmo PAD: **Ambiance 1 Pad**, **Nord Black Upright SF2** e **Hammond Organ SF2**.
Os originais foram convertidos com mapeamento de zonas, velocity, pan e loops
SF2 para `research/pad-samples/sf2-extra/` (arquivos SFZ + PCM WAV). O parâmetro
`sf2extra` (0 = sons originais, 1 = Ambiance, 2 = Black Upright, 3 = Hammond)
é separado dos IDs persistentes `padkind`/`bellmode` para manter a automação
dos projetos existentes. Todos usam os limites LOW/HIGH **somente no PAD**.

### Modo seguro: laptops antigos, especialmente STI IS1412

Para máquinas com 2 a 3 GB de RAM e GPU Intel antiga, o Windows ativa
automaticamente o modo seguro quando detecta menos de 4 GiB de RAM física.
Ele evita iniciar o editor egui/OpenGL (o REAPER pode oferecer seus controles
genéricos de parâmetros) e prepara NPNO/SFZ em threads de carregamento, fora
da inicialização crítica da track. Também é possível forçá-lo iniciando o
REAPER com a variável de ambiente `NORD_SAFE_MODE=1`. O valor 0 desativa
expressamente o modo seguro automático. Quando o áudio carrega assincronamente,
espere o status READY antes de tocar/gravar; não use o modo seguro para
renderização offline logo após abrir o projeto (o render pode começar antes do
fim do carregamento). No PC moderno, utilize o modo normal para manter o
editor visual e o primeiro frame pronto em render offline.

O máximo do PAD foi ampliado para compensar o volume baixo dos NSMP4. Medições
de áudio em C4, velocidade MIDI 110, mostraram Super M Pad cerca de 12 dB abaixo
de Warm Pad 1. O volume 100 oferece até +8 dB no Warm Pad 1 e +20 dB no Super
M Pad em relação à reprodução anterior; 0 continua silêncio exato. A faixa
automática 0–100 e o ID `padvol` continuam estáveis para preservar sessões,
embora sessões já existentes com PAD ativado soem mais altas. O ganho elevado
exige observar o medidor do REAPER em acordes e camadas fortes: não há limiter
escondido, para manter o som sem saturação artificial.

O sampler decodifica os NSMP4 originais do usuário, usando o parser aberto
nord-format 0.8.0: Warm Pad 1 possui 13 zonas de teclado e Super M Pad 30
zonas, com loops de sustentação. O carregamento/decodificação ocorre fora do
callback de áudio; o editor mostra LOADING/READY/ERROR. Se o projeto for
restaurado com PAD ON, a biblioteca selecionada é carregada durante a
inicialização para permitir renders offline completos.

Coloque os dois arquivos com os nomes exatos abaixo no diretório dos oito
.npno, ou configure NORD_PAD_DIR para o diretório que contém os .nsmp4:

 - `Warm Pad 1_NLA1 CL 4.1.nsmp4`
 - `Super M Pad_CL 4.1.nsmp4`

Para esta cópia de desenvolvimento, os arquivos baixados pelo usuário também
foram colocados em `research/pad-samples/nord-user/` e são encontrados
automaticamente se os pianos estiverem na raiz do projeto. Os arquivos NSMP4
não são embutidos nos bundles nem devem ser distribuídos sem a permissão
adequada. A engine PAD é uma reprodução independente de samples, com
envelopes/loops próprios, não uma emulação certificada do Nord Stage 4.

Abra a janela gráfica do **Nord PCM Research** nos efeitos/instrumentos do REAPER. O editor `nih_plug_egui` mostra **oito botões em uma grade 2×4** para trocar os instrumentos diretamente, sem fechar o REAPER:

| Seleção | Biblioteca local esperada |
|---|---|
| **Astoria Grand XL** | `Astoria Grand XL 6.1.npno` |
| **Royal Grand 3D XL** | `Royal Grand 3D XL 6.1.npno` |
| **Soft Grand XL** | `Soft Grand XL 6.2.npno` |
| **Felt Upright XL** | `Felt Upright XL 6.2.npno` |
| **Black Upright Lrg** | `Black Upright Lrg 6.1.npno` |
| **Italian Grand XL** | `Italian Grand XL 6.1.npno` |
| **EP8 Nefertiti XL** | `EP8 Nefertiti XL 6.2.npno` |
| **DX7 FullTines Lrg** | `DX7 FullTines Lrg 6.0.npno` |

A interface distingue **Carregando**, **Pronto para tocar** e **Erro ao carregar**; durante a troca, o instrumento anterior continua audível. A janela mantém **Master Gain** automatizável, padrão **0 dB (ganho unitário)**. Os IDs internos estáveis são **Astoria=0, Royal=1, Soft=2, Felt=3, Black=4, Italian=5, EP8=6 e DX7=7**.

**Compatibilidade com projetos e automação REAPER:** o parâmetro antigo **`piano` continua IntParam 0–5** (os seis pianos originais) exatamente como antes. Expandir esse mesmo parâmetro para 0–7 seria arriscado: uma automação antiga normalizada com valor `1,0` para Italian passaria a apontar DX7. Por isso foi criado um parâmetro adicional persistente **`electric`**: **0=usar piano antigo**, **1=EP8 Nefertiti (ID interno 6)**, **2=DX7 FullTines (ID interno 7)**. Os oito botões gerenciam ambos os parâmetros automaticamente. O host pode automatizar `electric` sem alterar os valores de `piano`; desativá-lo (0) restaura o último acústico escolhido. Em projetos anteriores o estado carregado é migrado para `electric=0` quando esse campo não existia; configurações elétricas já salvas mantêm seus valores. Isso preserva a escala `ID / 5` de `piano` e os valores inteiros existentes no chunk NIH-plug. Os índices 6/7 são IDs **internos de biblioteca**, não novos valores do parâmetro legado `piano`.

### Piano Timbre — OFF / Soft / Mid / Bright

O painel **Piano Timbre** disponibiliza quatro opções **independentes da biblioteca**: o mesmo ajuste permanece ao trocar entre os oito instrumentos, incluindo EP8 e DX7. O parâmetro persistente `timbre` aceita **0=OFF, 1=Soft, 2=Mid, 3=Bright**; valor padrão **OFF** para manter a reprodução seca e a sonoridade anterior dos projetos antigos. Soft/Mid/Bright solicitam à API `Engine::set_timbre(PianoTimbre)` do motor a coloração espectral opcional. A escolha pode ser alterada pelo editor ou pela automação do host e é reaplicada ao instrumento recém-carregado na troca, sem acesso a disco pelo callback.

Esta é uma implementação de **pesquisa independente** inspirada funcionalmente no controle de timbre de pianos digitais, **não um plugin Nord oficial e não uma garantia de coeficientes/sonoridade idênticos** a hardware proprietário. Os coeficientes do filtro são aproximações independentes, não extraídos de firmware Nord. Timbre é diferente da calibração de velocity: não recria Touch, nem altera os samples `.npno`.

### Acústica — Sympathetic Resonance (experimental)

O slider **Sympathetic Resonance** expõe o parâmetro persistente **`symres`**, de **0 a 1** internamente, exibido como **0% a 100%**. Começa em **0%**, que desativa completamente o processamento de ressonância simpática. Com **Timbre OFF + Sympathetic Resonance 0%**, a saída mantém a referência seca do `.npno`. Na interface a instrução é **“Experimental • 0% = NPNO original”**. O valor é restaurado com o projeto, funciona ao vivo e é reaplicado após cada troca entre os oito instrumentos. A configuração não altera o PCM nem adiciona compressor, limiter ou reverb. A presença dos bancos acústicos de release/ressonância em cada EP/DX depende das amostras e da auditoria do motor, não do seletor visual.

São **dois recursos acústicos distintos**: o banco PCM de ressonância já gravada nos `.npno` é selecionado pelo motor quando notas são acionadas com **pedal CC64 abaixado** (quando o arquivo fornece esse banco); a nova **ressonância simpática sintetizada** é um modelo modal *experimental* de vibração entre cordas, ativado pelo estado de teclas e pelo pedal, com intensidade opcional de 0–100%. Esses filtros são **aproximações independentes**, sem extração de coeficientes Nord nem promessa de reprodução fiel de hardware. O nome exposto não é um endosso oficial da fabricante.

### Sensibilidade, calibração do Roland EX20A e medição MIDI

O editor gráfico contém controles **persistentes no projeto REAPER**, independentes do Master Gain:

| Parâmetro do plugin | Intervalo | Padrão | Função |
|---|---|---|---|
| **Velocity Input Min** | 1–126 | **1** | Menor ataque MIDI físico a considerar no remapeamento |
| **Velocity Input Max** | 2–127 | **127** | Maior ataque MIDI físico a considerar no remapeamento |

O painel **Leitura MIDI / Velocity** mostra a velocidade MIDI **bruta** da última tecla tocada e a **menor/maior** velocity recebidas desde o último reset, além da velocidade **Efetivo ao motor** depois do remapeamento de entrada. O botão **Reiniciar estatísticas MIDI** zera apenas as medições da instância, sem alterar os parâmetros salvos ou o áudio. Se ainda não há notas, mostra travessões. Pressionar Note On com velocity zero é equivalente a **Note Off** e **não** entra nas estatísticas.

Para calibrar um **Roland EX20A** (ou outro teclado), inicie com Min=1 e Max=127. Toque **bem suavemente** diversas vezes e observe a mínima real, por exemplo 50; em seguida toque **bem forte** diversas vezes e observe a máxima real, por exemplo 120. Use esses números como Input Min e Input Max, pressione reiniciar estatísticas e compare. Nesse exemplo o MIDI físico bruto 50 vira velocity **1** para escolher o sample mais suave, e 120 vira **127**; golpes intermediários recebem valores proporcionais. O remapeamento é linear e saturado em 1..127: abaixo de Min continua 1, acima de Max continua 127. Se a automação causar Max menor/igual a Min, o limite efetivo de Max será Min+1, e a interface avisa. **Os valores brutos da tela são observações do MIDI recebido, não garantias da faixa mecânica do teclado.**

O wrapper **não aplica nenhuma curva de amplitude nem preset de sensibilidade**: sua única transformação é a calibração linear da entrada. A biblioteca/amostra de ataque é escolhida pelo `nord-engine` a partir da velocity **efetiva**, e a amplitude do ataque obedece à proporção neutra `velocity/127`. Não há Heavy, Medium ou Light em nenhuma etapa. Para avaliar a resposta física do teclado, observe primeiro o MIDI bruto e depois calibre Min/Max. Os parâmetros de velocity não fazem ganho/normalização PCM nem substituem o Master Gain.

Comandos de validação sem abrir REAPER:

```sh
cargo test --release --lib
NORD_TEST_NPNO="$PWD/../../Felt Upright XL 6.2.npno" cargo test --release --lib optional_hot_swap_restores_timbre_resonance_and_retains_engine_audio -- --nocapture
NORD_TEST_SWITCH_DIR="$PWD/../.." cargo test --release --lib optional_real_zero_resonance_is_exact_pcm_dry_for_all_six_pianos -- --nocapture
```

Todos os arquivos precisam estar na mesma pasta. O plugin procura esse diretório nesta ordem:

1. `NORD_NPNO_DIR`, se definido, contendo o caminho **absoluto da pasta** das oito bibliotecas (esta opção tem prioridade).
2. Pasta que contém o arquivo apontado por `NORD_NPNO_PATH` (configuração da seleção inicial).
3. Pasta que contém o caminho salvo em `~/.config/nord-vst3/instrument.path` (ou `$XDG_CONFIG_HOME/nord-vst3/instrument.path`). O arquivo contém **uma única linha** com caminho absoluto. Um exemplo do formato está em `instrument.path.example`.

O piano inicial da primeira abertura é identificado pelo nome em `NORD_NPNO_PATH`/`instrument.path`, com **Felt Upright** como padrão quando não houver nome correspondente. Após salvar um projeto REAPER, o parâmetro `Piano` recuperado do projeto determina a seleção inicial. O binário não incorpora nomes de usuário nem diretórios privados.

Exemplo, executado na raiz do projeto que contém os pianos:

```sh
mkdir -p "$HOME/.config/nord-vst3"
printf '%s\n' "$PWD/Felt Upright XL 6.2.npno" > "$HOME/.config/nord-vst3/instrument.path"
```

O carregamento valida o arquivo e reconstrói **todos** os bancos e camadas PCM. O primeiro piano ainda é carregado **sincronamente em `Plugin::initialize()`**, garantindo MIDI e áudio desde o primeiro bloco até em renders offline acelerados. Cada troca posterior ocorre em **thread de carregamento**, que prepara um `Engine` inteiro antes de enviá-lo ao processador. O processador troca motores apenas **no limite entre blocos** de áudio; motores anteriores são encaminhados para descarte fora da callback. A callback de áudio não executa `decode`, acesso a disco ou construção do resampler.

Os instrumentos decodificados são mantidos em cache por caminho e compartilhados via `Arc` entre instâncias. As seis bibliotecas acústicas anteriores podem consumir **vários GiB de RAM** no conjunto; EP8/DX7 possuem arquivos menores, mas também requerem memória para seu PCM decodificado. Carregar as **oito bibliotecas** em uma sessão aumenta o uso de RAM, sem contar o DAW e outras alocações. Esta é uma etapa de pesquisa orientada à fidelidade. O instrumento anterior permanece tocando até o novo estar pronto; no momento da troca, as vozes antigas são descartadas imediatamente, podendo haver um clique ou interrupção audível da cauda. Pressionar a tecla novamente aciona a biblioteca selecionada; sustains antigos não passam ao novo instrumento. Em caso de falha, o anterior permanece em uso e a GUI mostra o erro. Os `.npno` são somente lidos, nunca modificados.

Para verificar se há áudio logo na primeira janela de render sem iniciar um host, use o teste de smoke opcional com um arquivo local real:

```sh
NORD_TEST_NPNO="$PWD/../../Felt Upright XL 6.2.npno" cargo test --release --lib offline_smoke_prepares_audio_before_first_render -- --nocapture
```

Para testar **somente EP8 e DX7 reais**, sem iniciar REAPER (teste leve de hot-swap/áudio):

```sh
NORD_TEST_ELECTRIC_DIR="$PWD/../.." cargo test --release --lib optional_electric_pianos_load_and_hot_swap_without_daw -- --nocapture
```

Para testar todas as **oito bibliotecas** reais sem iniciar REAPER (consome bastante memória enquanto os pianos são retidos em cache):

```sh
NORD_TEST_SWITCH_DIR="$PWD/../.." cargo test --release --lib optional_real_hot_swap_delivers_audio_from_eight_distinct_pianos -- --nocapture
```

## Teste no REAPER (sem instalação global)

Os bundles têm os nomes **`target/bundled/nord-vst3.vst3/` e `target/bundled/nord-vst3.clap`**. Para adicionar o VST3 diretamente pelo diretório de desenvolvimento, imprima o caminho absoluto:

```sh
cd research/nord-vst3
printf '%s\n' "$PWD/target/bundled"
```

No REAPER abra **Preferences → Plug-ins → VST → VST plug-in paths** e acrescente esse diretório à lista. Faça rescan após a compilação. Uma alternativa reversível, sem copiar binários, é criar links simbólicos por usuário (somente se ainda não existirem):

```sh
mkdir -p "$HOME/.vst3" "$HOME/.clap"
ln -s "$PWD/target/bundled/nord-vst3.vst3" "$HOME/.vst3/nord-vst3.vst3"
ln -s "$PWD/target/bundled/nord-vst3.clap" "$HOME/.clap/nord-vst3.clap"
```

Nesta máquina de desenvolvimento o agente principal já preparou esses dois links, junto do arquivo de configuração para o Felt Upright. Não execute `ln -s` uma segunda vez se eles já estiverem presentes. É possível removê-los sem tocar no plugin original com `rm "$HOME/.vst3/nord-vst3.vst3" "$HOME/.clap/nord-vst3.clap"` (somente depois de conferir que são os links criados para o teste).

Para escolher um dos oito instrumentos locais e **abrir o REAPER somente quando você decidir**, use a partir da raiz do projeto:

```sh
research/nord-vst3/launch-reaper.sh felt
# Outras opções: astoria, royal, soft, black, italian, ep8/nefertiti, dx7/fulltines
```

O launcher exporta o caminho absoluto em `NORD_NPNO_PATH` e impede abrir uma segunda instância do REAPER. Para **trocar entre os oito instrumentos enquanto o REAPER já está aberto**, basta usar os botões na interface do instrumento; o launcher só é necessário para determinar o piano inicial quando desejar. Não muda arquivos de configuração nem instala o plugin. No REAPER, carregue **Nord PCM Research** como instrumento virtual, ative MIDI input (ou desenhe notas em um item MIDI) e habilite monitoramento/armamento da faixa. Teste C4 (MIDI 60), acordes, note-offs e CC64 com valores 0, 63, 64 e 127; confira áudio L/R e compare as oito bibliotecas após cada status **Pronto para tocar**.

**Futuras bibliotecas:** para chegar a dezenas de `.npno`, é possível evoluir para descoberta automática de diretório feita fora de `process()` e uma lista de nomes persistentes. Os parâmetros atuais usam IDs fixos para garantir que projetos salvos continuem carregando os mesmos instrumentos; ordenar dinamicamente arquivos por nome e reutilizar seus índices **quebraria a seleção desses projetos**. Numa evolução, nomes estáveis (ou UUIDs) devem ser persistidos e traduzidos para índices de GUI, mantendo 0–5 reservados às seis bibliotecas originais e 6–7 para EP8/DX7 internamente.

## Eventos e comportamento atual

- **Entrada:** todas as 16 portas/canais MIDI recebidos são tratados como teclado único, com Note On/Off, Note On de velocidade zero como Off, Note Choke e sustain CC64. **Choke é distinto de Note Off**: pede ao motor que interrompa somente aquela tecla, sem disparar sua amostra de release; Note Off legítimo ainda aciona a soltura gravada no NPNO. CC120/123 limpam as vozes. Velocity normalizada do host é quantizada para 1..127 no contrato atual do motor. Valores MIDI não finitos ou negativos são ignorados em Note On/CC64 para evitar disparos de release ou levantamento de pedal falsos. Eventos são executados no offset exato da amostra fornecido pelo host, incluindo vários eventos simultâneos; uma chamada de processo de zero frames também consome os eventos MIDI para não perder Note Off/CC64.
- **Saída:** apenas estéreo, `f32`, sample rate negociado pelo host; a renderização chama `Engine::render_frame()` por amostra, respeitando os offsets de eventos dentro do bloco. Parâmetro automatizável **Master Gain**, padrão **0 dB (unity)**, com transição suave de 15 ms **somente na mudança de ganho manual/automatizada** e faixa −30 a +6 dB; sem EQ, compressor, limiter, reverb ou envelopes de nota artificiais.
- **Estado:** a inicialização aguarda a primeira decodificação terminar, de modo que os eventos MIDI do primeiro bloco são executados. Trocas posteriores são assíncronas e exibem o estado no editor gráfico. Os samples dos pianos não são serializados no projeto REAPER; apenas a seleção do piano e os demais parâmetros são salvos.
- **Escopo:** `nord-engine` emula parcialmente a dinâmica, e sua equivalência acústica com um Nord real **ainda não foi comprovada**. Não redistribua os samples proprietários.

**Diagnóstico de estalos/release:** o wrapper não aplica nenhum ganho especial no evento Note Off: o Master Gain padrão é 0 dB e é enviado uma vez ao motor, sem multiplicação extra. O nível de PCM de release, sua relação com a velocity do ataque e as transições de vozes pertencem ao `nord-engine`, não a esta camada MIDI. A troca de biblioteca ainda substitui o motor no limite entre blocos, interrompendo caudas do piano anterior; isso pode gerar um clique **ao trocar de instrumento**, mas não explica isoladamente estalos em cada Note On. Para testar a distinção Choke sem abrir o DAW, use `NORD_TEST_NPNO="$PWD/../../Felt Upright XL 6.2.npno" cargo test --release --lib optional_real_choke_damps_one_note_without_spawning_release_or_killing_chord`.

### Standalone JACK opcional

NIH-plug também oferece um executável standalone com suporte a JACK/PipeWire e MIDI, porém ativa dependências extras. Para compilar quando necessário:

```sh
cargo build --release --features standalone --bin nord-standalone
./target/release/nord-standalone --help
```

Ele não é necessário para usar VST3/CLAP nem instala serviços ou programas de terceiros.

### Licenças

Os exemplos e o framework NIH-plug são ISC, mas os **bindings VST3 usados pelo NIH-plug são GPLv3**. Qualquer distribuição do bundle VST3 exige verificar e cumprir os termos das dependências; nesta etapa os bundles são somente para testes locais privados. CLAP não depende desses bindings para seu formato, mas esta compilação exporta os dois formatos.
