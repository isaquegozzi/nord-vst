# Nord PCM Engine

## Abstração `SampleBank` e suporte aberto a SoundFont (`.sf2`) e SFZ (`.sfz`)

O motor `nord-engine` agora expõe a trait [`SampleBank`](src/bank.rs) para desacoplar o pipeline DSP em tempo real do formato de origem das amostras:

- **SoundFont 2 (`.sf2` — `Sf2Bank`):** parser nativo em Rust puro (sem dependências externas nem `unsafe`), com suporte a listagem e seleção de presets (`NORD_SF2_PRESET`), pareamento estéreo automático L/R, camadas de velocity, pan/atenuação/afinação, loops nativos com decay/release e suporte a *Acoustic Sample Soft* em pianos multi-velocity.
- **SFZ (`.sfz` — `SfzBank`):** parser em Rust puro com `<control>` (`default_path`, `note_offset`), herança `<global>`/`<master>`/`<group>`/`<region>`, `#define`, `#include` relativo seguro, nomes de notas MIDI (`c4`, `F#3`, `eb2`), caminhos com espaços, WAV 8/16/24/32-bit PCM & float32 via `hound`, e `trigger=release` mapeado diretamente para o banco de soltura de teclas.
- **NPNO (`.npno` — `Instrument`):** implementa `SampleBank` mantendo compatibilidade 100% preservada com `Engine::new(Arc<Instrument>, rate)` e todos os binários de auditoria.
- **Prova automatizada de zero alocações no thread de áudio (`tests/rt_no_alloc.rs`):** usa um `#[global_allocator]` instrumentado para comprovar **0 alocações, 0 desalocações e 0 realocações** durante a renderização, troca de timbre, pedais CC64/66/67 e sobrecarga de polifonia, além de testes reproduzíveis de precisão de afinação do resampler sinc e resposta espectral Goertzel dos timbres com sinais sintéticos.

---

## Soft mais equilibrado e ressonância modal conservadora

O Soft acústico agora limita a seleção a 2 camadas gravadas mais suaves e compensa diferenças espectrais por voz (shelf de até 5dB em 0,25dB por passo, coeficientes precomputados no carregamento). Velocidade MIDI, amplitude e releases permanecem expressivos, sem processamento em OFF. Ressonância simpática experimental tem menor Q, cauda mais curta e 2,8% wet máximo, evitando acúmulo de harmônicos metálicos com pedal aberto. O modo Dry com symres=0 segue sem DSP modal. Auditoria detalhada em `../NORD_AUDIO_VISUAL_REVISION_20261022.md`.


## Soft acústico de gravação real

O Soft acústico agora pode escolher uma gravação de golpe mais suave, com análise de balanço espectral FFT/Hann **offline** em cada NPNO e roteamento leve no NoteOn. Mantém velocity, release e PCM original; MID/BRIGHT continuam por EQ e EP8/DX7 preservam o Soft de filtro. Para A/B: selecione Soft e compare o novo modo Sample Soft com o EQ clássico. Documentado em ../NORD_SOFT_TIMBRE_IMPLEMENTATION_2026.md, com ferramenta npno-soft-audit.


## Calibração de volume do NPNO + Dynamic Compression

O motor agora aplica o **gain global de cabeçalho NPNO** (`global_gain_raw`, signed 0,1dB/unidade, confirmado em hardware na documentação do parser `nord-format`), que anteriormente era armazenado mas ignorado. Os oito bancos possuem ganho de +2,9 a +10,0dB. O modo `set_library_gain_enabled(false)` permite recuperar o nível antigo com os mesmos samples e MIDI; o modo diagnóstico PCM bruto permanece uma referência ao arquivo decodificado. A compatibilidade de presets antigos está no VST3: um projeto antigo abre com ganho NPNO OFF até o músico ativá-lo; instância nova abre ON. **Master Gain do projeto (inclusive −4dB histórico) continua salvo normalmente**. Em fortes acordes monitore os picos: não há limiter automático.

O novo `set_dynamic_compression(0..=3)` é opcional, padrão **OFF**, e levanta notas suaves por um ganho por tecla/velocity sem tocar no PCM nem mudar o ataque/envelope. A seleção tímbrica da gravação continua idêntica. Não reintroduz Touch Heavy/Medium/Light. As curvas experimentais 1..3 não são coeficientes oficiais Nord. Pesquisa, tabela por banco e prioridades em `../PIANO_ENGINE_DEEP_DIVE_2026.md`.


## Evolução da expressão e da qualidade de reprodução (22/10/2026)

Nesta etapa a melhoria sonora concentra-se em **pedais e consistência de timbre entre notas**. Os oito NPNO permanecem intactos. Os consertos anteriores de estalos e release foram mantidos.

- **Reamostragem com cutoff contínuo:** em vez de saltar entre 16 filtros de antialias, o sinc de 32 taps interpola os coeficientes dos dois filtros vizinhos conforme `step`/afinação. Remove a mudança artificial de brilho ao cruzar limites dos bins (inclusive `step=1.0`) mantendo rejeição de alias. Não muda timbre em `step <= 1` nem modo PCM bruto.
- **CC64 0..127:** 0 reproduz exatamente o damper anterior (24ms), 64..127 conserva sustain completo. Valores intermediários 1..63 usam amortecimento gradualmente mais lento, chegando a aproximadamente 364ms em CC63. É um primeiro modelo acústico reversível para pedal contínuo, sem reivindicar a curva de meio pedal Nord; a retenção total acima de 64 permanece sem alteração.
- **CC66 sostenuto:** captura apenas notas cujas teclas estão pressionadas quando o pedal desce. Essas notas permanecem enquanto o CC66 estiver ativo, mesmo após soltá-las; notas tocadas depois seguem normais. CC64 e CC66 podem coexistir, com liberação só quando nenhum deles sustenta a voz. O ressonador simpático opcional reconhece as cordas capturadas.
- **CC67 pedal suave:** novos ataques escolhem camada de velocity aproximadamente 80% mais suave, utilizando **apenas gravações NPNO existentes**, com sua amplitude MIDI linear correspondente. Notas em andamento não são processadas ou filtradas retroativamente. É uma aproximação de una corda e só atua se a DAW/controlador enviar CC67; o controle de Touch continua removido.

**Comparação auditiva local:** `cargo run --release --bin npno-expression-audit -- '../../Royal Grand 3D XL 6.1.npno' royal-expression` produz cinco WAVs estéreo/48kHz, 3s cada: `royal-expression-{dry,half,full,sostenuto,soft}.wav` com timbre OFF e ressonância simpática 0. Pode usar o mesmo comando com EP8 ou DX7 para comparar resposta das amostras elétricas. São testes musicais, não captações de Nord físico.


## Correção atual — estalos e soltura excessiva

O usuário ouviu estouros em praticamente toda nota no Roland EX20A e ruídos de soltura desproporcionais. **Auditoria nos seis NPNO reais** mostrou que os releases antigos tocavam sempre no ganho1.0, independentemente da intensidade do ataque, ficando até 17dB mais altos em toques fracos; `note_off`, `retrigger` e fim de PCM também descartavam a onda abruptamente. Corrigido com normalização contextual de release (RMS do começo de Attack/Release medido durante importação, velocity e idade da nota), curtos fades de segurança de 2,5–24ms, guarda de fim de PCM 12ms, Choke sem release mecânico, e pool de vozes com reserva para fading sem alocação no callback. **Esses fades são reparos técnicos de descontinuidade digital**, não reverberação, equalização, looping, compressão ou novos sons.

Detalhes, valores e testes em `../NPNO_DECLICK_ANALYSIS.md`. A resposta *Piano Timbre* e a ressonância simpática continuam opcionais; **OFF + 0%** preserva o timbre do PCM original com as transições anticlique necessárias para reprodução normal. O modo de diagnóstico `audition_raw_pcm=true` ainda reproduz a gravação sem fades, para comparação bit a bit. Não há garantia de fidelidade Nord para ganho de key-off sem gravações controladas de hardware real.

## Pesquisa de fidelidade acústica (etapa nova, 22/10/2026)

Leia a análise detalhada `../NORD_SOUND_ENGINE_RESEARCH.md`, cruzada com os manuais oficiais Nord Grand 2, Nord Piano 6 e Nord Electro 7 e com inspeção exaustiva dos 7.736 registros dos seis NPNO.

Foram introduzidos **dois processadores INDEPENDENTES e opcionais**, com parametrização persistida no VST3i:

- `PianoTimbre` / `timbre.rs`: **Off** (bypass do sinal original), **Soft** (atenua agudos, enfatiza discretamente graves), **Mid** (reduz extremos para destaque dos médios), **Bright** (reforça agudos). Os filtros estéreo são dois shelves biquad RBJ com equações verificadas pelo W3C e mudança suave de 30 ms; a resposta espectral é baseada na descrição pública da Nord mas os valores internos são **aproximados e NÃO são os coeficientes do firmware Nord**. `set_timbre()` pode ser chamado dentro do bloco de áudio sem alocar ou bloquear.
- `SympatheticResonance` / `resonance.rs`: **protótipo experimental desligado por padrão** (`set_sympathetic_resonance(0.0)`). Ressonadores modais, excitados pelo áudio e liberados pelas notas seguras/CC64, geram ressonância fraca adicional em harmônicos de cordas não abafadas. Isso é SEPARADO do banco NPNO `Resonance` gravado com pedal pressionado, já presente e reproduzido desde as primeiras versões. Seus valores de Q/damping/level são aproximações, não extraídos do motor Nord. Não ativar como simulação comprovada sem comparação auditiva controlada.

**Alta qualidade do resampling:** a mesma interpolação Blackman sinc de 32 taps/1024 fases passou a escolher entre 16 filtros passa-baixas em função da velocidade de leitura do PCM, evitando aliasing de agudos quando a amostra precisa ser tocada em altura maior e/ou a taxa do host é menor. Foi adicionado teste específico de rejeição de alias; no timbre Off e ressonância 0 não há EQ/aditivos.

**Validação:** `cargo test --release` com 17 testes, incluindo compatibilidade dry, alteração de Timbre, resposta espectral e estabilidade modal, sem alteração de sample PCM. `cargo run --release --bin npno-acoustics-audit -- '../../Royal Grand 3D XL 6.1.npno' royal-acoustic` cria cinco WAVs de 4 segundos com o mesmo MIDI, medindo RMS/pico/tempo de CPU. Off/Soft/Mid/Bright também preservam a seleção de camadas originais e não criam amostras proprietárias novas. O capítulo de Timbre não reinstitui nenhum modo de teclado Heavy/Medium/Light: permanece a **velocity de entrada linear** com Min/Max independente.

**Ainda não implementado corretamente:** estrutura real de loop/sustain >4–5s, envelopes proprietários `trim`/`ladder`/`decay`, transição de damper e meio pedal da Nord, sostenuto/una corda, ruído próprio do pedal, Soft Release dinâmico, algoritmo preciso de String Resonance, Dynamic Compression e Unison. Eles estão documentados na pesquisa em vez de apresentados como equivalentes através de DSP inventado.

## Modo seco NPNO (versão atual)

Conforme solicitação do usuário, o caminho sonoro base é: reconstrução exata PCM estéreo do `.npno` → roteamento MIDI de camada/banco (`Attack`, `Resonance` com CC64, `Release`) → amplitude de **velocity** e ganho calibrado de release → fades técnicos anticlique nas transições → reamostragem sinc/afinação para a nota e taxa do host → saída linear em **ganho unitário (1,0)**. Não há reverb, compressão, saturação, limiter, extensão da cauda, loop artificial ou decaimento sintético. O EQ Piano Timbre e a ressonância simpática podem ser ativados explicitamente; o padrão permanece OFF/0%. Release é a gravação original NPNO, com a camada escolhida conforme a velocidade, mas reproduzido mais baixo quando necessário para corresponder à força da nota e evitar o defeito reportado.

**Fidelidade e tradeoffs:** notas sustentadas pelo teclado ou CC64 só tocam enquanto o PCM original durar (em geral 4–5s nas notas médias), sem inventar caudas além do arquivo. Esse corte temporal continua existindo mas sua borda é suavizada em 12ms. Os valores de fades e ganho de soltura são empíricos e precisam de A/B em Nord físico. Polifonia em acordes fortes pode ultrapassar 0dBFS e clipar no conversor/DAW: o motor **não limita ou comprime** o sinal. O usuário pode diminuir voluntariamente o Master Gain do plugin se precisar.

O `output_gain` da engine é `1.0` por padrão. O VST3 abre com Master Gain em **0 dB**. **Não existe mais controle nem modo de Touch** (Heavy, Medium ou Light): as três curvas foram totalmente removidas, inclusive do motor. A amplitude de ataque recebe somente uma correção MIDI **linear** `velocity / 127`, com `velocity=0` reservado a Note Off. Para instrumentos `.npno` diferentes, a camada de amostra ainda é escolhida pelos metadados de velocity. Em projetos REAPER antigos o Master Gain salvo (por exemplo −4 dB) permanece até o usuário alterá-lo; um parâmetro Touch legado, se existir no projeto antigo, não é aplicado.

**Prova:** `cargo test --release` aprova os testes de declick, keyoff normalizado, key repeat, Choke, voice pool, pedal, resampler e modo PCM bruto bit-exato. A auditoria de 54 casos NPNO reais aprovou soltura proporcional e transições abaixo de 0,006 amplitude máxima instantânea. A calibração de faixa MIDI está documentada em `../VELOCITY_NORD_EX20A.md`, sem qualquer seletor de Touch. Não há alegação de reprodução perfeita do Nord sem A/B no hardware real.

## Histórico de correções experimentais anteriores (substituídas pelo modo seco)

Foram investigados relatos de fim de nota depois de ~4 segundos, quase nenhuma dinâmica no Royal Grand 3D e embolamento ao manter pedal CC64 pressionado e soltar várias teclas em seguida. O **ruído mecânico de soltura não era alto** e não foi tratado como defeito de volume fixo.

- **Sustain além dos ~4–5 s originais:** strokes de ataque/ressonância possuem duração finita (C4 Royal 4,93 s, Astoria 4,46 s, Soft 4,91 s, Felt 5,34 s), mas nota MIDI/pedal podem permanecer pressionados. Uma extensão da cauda final é agora reproduzida com repetição de seção tardia (~1,25 s), crossfade (~0,25 s) e amortecimento gradual dependente da região do teclado. **É uma aproximação experimental e NÃO uma cópia comprovada dos loops do firmware Nord**. As quatro marcas do arquivo são estruturais e sua semântica acústica permanece desconhecida; não usamos cortes arbitrários desses marcadores.
- **Sensibilidade (velocity) antiga, removida:** a primeira correção usava `0.045 + 0.955*(vel/127)^1.85`, com piso de ~−27dB; uma revisão posterior usou `0.001+0.999*(vel/127)^expoente` com Heavy/Medium/Light. **Ambas as curvas foram removidas**. O motor atual usa somente amplitude linear `velocity / 127` e seleciona a camada tímbrica pelos valores armazenados no `.npno` 0x464, não pela divisão uniforme do índice. O Royal C4 tem variação bruta de ~4 dB entre as camadas; ainda falta calibrar a faixa de entrada efetiva do Roland.
- **Pedal e ressonâncias:** seguimos selecionando o banco `Resonance` gravado quando CC64 está pressionado (ele **substitui** `Attack`, não é um efeito de reverb misturado por cima). O sustain retém essas vozes enquanto a tecla for solta com pedal baixo, mas a extensão da gravação decai para não acumular energia constante. Repetir a mesma tecla faz um fade de 80 ms na voz anterior. Ao subir o pedal, as notas liberadas recebem fade e as amostras de release permanecem audíveis, escaladas de acordo com a velocidade original e com a idade da nota para não provocar uma nova rajada de transientes após 8–10 segundos.

**Validação reproduzível:** `cargo test --release` executa testes de ganho monotônico mesmo quando há apenas uma camada, de nota segurada por 9 s apesar da fonte de 3 s, e de release após sustentação longa sem disparar em nível de tecla recém-pressionada. Para testar com amostras reais: `cargo run --release --bin npno-playcheck -- '../../Royal Grand 3D XL 6.1.npno' royal-revised`; o executável cria WAVs separados `royal-revised-hold.wav` (14s), `royal-revised-velocity.wav` (7s) e `royal-revised-pedal.wav` (13s), e imprime RMS/vozes por segundo. Os pianos Black Upright Lrg e Italian Grand XL, incluídos posteriormente, também passaram integralmente pelo decodificador e pelos três cenários. Não foi testada a resposta auditiva no teclado físico do usuário nesta rodada; é o próximo teste humano.

Auditoria adicional: `cargo run --release --bin npno-velocity-audit -- '../../Royal Grand 3D XL 6.1.npno'` mede RMS dos 200ms iniciais nas teclas 48/60/72 para 10 velocidades com a **resposta linear única**, sem modo Touch. O plugin expõe `Velocity Input Min/Max` para mapear a faixa recebida do Roland e monitorar valores MIDI brutos. Pesquisas anteriores e calibração de controlador em `../VELOCITY_NORD_EX20A.md`.

**Limites:** amplitude de release, decaimento exponencial, duração/crossfade de loop e curva de velocity são decisões de engenharia **provisórias** com comportamento mensurável, não parâmetros Nord verificados. Para uma cópia mais fiel, precisamos identificar função dos campos `trim`, `decay` e `ladder`, localizar a sustentação real da Nord e comparar captura MIDI + áudio A/B no hardware Nord. Não comprimir nem redistribuir os `.npno`.

Motor experimental separado da interface de DAW. Os arquivos `.npno` permanecem intactos e no diretório original. Na importação o motor valida o checksum CBIN e decodifica **todos** os strokes para PCM estéreo original, sem alterar seu conteúdo. Não comprime, reduz bit-depth, nem descarta camadas de dinâmica.

## Testar no Arch

```sh
cd research/nord-engine
cargo run --release --bin nord-render -- '../../Felt Upright XL 6.2.npno' demo-felt.wav
```

`demo-felt.wav` (WAV float32, estéreo, 48 kHz, 7 segundos) contém ataques, acordes, sustain e release, destinado à comparação e inspeção no REAPER. Para verificar a reprodução de arquivos reais sem criar WAV, execute `NORD_TEST_NPNO='../../Felt Upright XL 6.2.npno' cargo test --release -- --nocapture`.

Para conferir diretamente a amostra gravada, sem o filtro de reamostragem, alterações de afinação ou ganho do motor, existe o **modo de audição PCM bruto**: `NORD_AUDITION_RAW_PCM=1 cargo run --release --bin nord-render -- '../../Felt Upright XL 6.2.npno' demo-raw.wav 35002`. Este modo toca as gravações originais quadro a quadro na taxa nativa (usa apenas a camada 0 por root); o comportamento dos pedais segue o protótipo. É uma referência dos arquivos, não uma emulação completa do Nord.

### Primeiro teste no REAPER

O código irmão `../nord-vst3/` produz um instrumento VST3 e CLAP. No computador de desenvolvimento há links locais `~/.vst3/nord-vst3.vst3` e `~/.clap/nord-vst3.clap` e o arquivo de seleção de piano `~/.config/nord-vst3/instrument.path` começa com Felt Upright. O projeto MIDI `reaper-smoke.rpp` pode ser aberto no REAPER, onde o plugin aparece como `Nord PCM Research`.

Foi validado também fora da interface, numa instância isolada do host: `reaper -newinst -nosplash -renderproject reaper-smoke.rpp`. O resultado `reaper-vst3-smoke.wav` tem 5,5 segundos estéreo/48kHz, pico medido −15,3 dBFS e média −29,5 dBFS. Isso confirma áudio real na exportação offline do VST3 corrigido. Ao atualizar o bundle é preciso reiniciar o REAPER para carregar a nova biblioteca. A execução em tempo real ao tocar teclado físico permanece para teste humano, assim como a comparação com Nord verdadeiro.

## Fidelity ledger

**Confirmado** — byte-to-byte decoder do `nord-format` v0.8, verificação de checksum e continuidade entre blocos; todos os bancos, camadas e canais são mantidos em sua resolução original (PCM 16-bit, 35.002 Hz). O ponteiro de cada tecla é roteado pelo mapa do arquivo.

**Reprodução implementada com parâmetros de teste** — pitch para root vizinho com taxa semitonal, correção de afinação 0,7 cents por unidade de tabela (valor aproximado do parser), resampler sinc de 32 taps (Blackman, 1024 fases), 256 vozes, CC64 (com banco de ressonância em ataques com pedal acionado), banco release ao soltar a tecla e master unitário. Nenhum fade/envelope artificial é aplicado na versão seca. Esses parâmetros **não** demonstram equivalência à Nord; o propósito é ter uma base MIDI + áudio reproduzível para comparar.

**Fidelidade ainda depende de medir** — valores `layer` nas bibliotecas 0x464 sobem além de 127, enquanto uma curva publicada pelo parser foi inferida a partir de outros experimentos; implementamos por padrão seleção proporcional entre as camadas registradas (`VelocityMode::Distributed`) que é EXPLICITAMENTE provisória. `VelocityMode::FixedLayer` pode fixar uma gravação para fazer análise direta. O campo `trim` bruto possui valores assinados, porém sua escala não foi confirmada; preservado sem aplicar. `global_gain_raw` e `decay_raw` também são preservados, mas não são aplicados até identificar sua transferência com instrumento real. Não há ainda o cálculo real de ressonância simpática, meia posição de pedal, release velocity ou efeito da eletrônica/equalizadores Nord.

Na versão atual a importação aloca os ~700-830 MiB de PCM para cada piano; otimização, streaming e cache virão depois da verificação de timbre e eventos no computador forte.

O motor constitui pesquisa local. Não redistribuir os samples originais.
