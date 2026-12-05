# Diagnóstico Nord no REAPER Windows (Toshiba IS1412)

Este diretório contém quatro pontos de entrada para o pendrive. Copie-os **para a raiz do pendrive**, no mesmo nível de `Nord.vst3`, `Nord.clap` e `Samples/`, mantendo os pares `.cmd`/`.ps1` juntos:

- `Abrir-REAPER-Nord.cmd`: define somente para a sessão os caminhos dos NPNO e PADs; com menos de 4 GiB de RAM escolhe DX7 para um projeto novo, se disponível.
- `ABRIR-REAPER-NORD-MODO-SEGURO.cmd`: passa `-ModoSeguro`, define `NORD_SAFE_MODE=1` no processo REAPER e escolhe um NPNO pequeno. Comece por esse atalho no Toshiba.
- `Diagnosticar-Nord.cmd`: executa `Diagnosticar-Nord.ps1` e grava `Diagnostico-Nord-REAPER.txt` **na mesma pasta**, sem privilégios de administrador e sem alterar o sistema.

Feche qualquer REAPER já aberto antes de iniciar pelos atalhos; caso contrário o REAPER pode reutilizar um processo que não herdou os caminhos do pendrive. Para iniciar normalmente, basta clicar no CMD; se o Windows pedir, localize `reaper.exe` na instalação do próprio computador. Ambos os atalhos exigem os arquivos pessoais `.npno` em `Samples/NPNO/` e os sons `.nsmp4`/`.sfz`/`.wav` em `Samples/PAD/`. Se abrir um projeto salvo, a seleção de piano armazenada no projeto prevalece sobre o piano inicial do atalho.

O relatório coleta: versão/build/arquitetura do Windows; modelo da CPU, núcleos e arquitetura em bits (WMI não expõe de forma confiável as flags AVX/SSE4); RAM total/livre; espaço livre na unidade do script; tamanho e presença dos plugins e de **nomes conhecidos** de bibliotecas; RAM privada de instâncias de `reaper.exe`; até dez eventos de falha recentes do REAPER em `Application` (IDs 1000, 1001, 1002), seus nomes de executável/módulo e código da exceção. Para ampliar ou reduzir a janela, rode `powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\Diagnosticar-Nord.ps1 -Dias 7` dentro do diretório; o período é limitado a 1–30 dias. Se a leitura dos eventos estiver bloqueada, o script registra a limitação.

**Privacidade:** nomes de usuário, caminhos completos, unidade/volume pessoal, endereços IP, serial, projetos REAPER, dados MIDI, conteúdo dos samples, detalhes de registro WER e dumps de memória **não são coletados**. O relatório não envia nada pela internet. O arquivo é salvo no pendrive e você decide se quer compartilhá-lo. Somente nomes de arquivos de bancos conhecidos e metadados técnicos entram nele.

Se o REAPER fechar ao inserir o plugin, faça o teste com projeto vazio, modo seguro e **apenas um Nord**. Depois execute `Diagnosticar-Nord.cmd`. Um evento `Application Error` 1000 com módulo `Nord.vst3` ou `reaper.exe` e exceção `0xc000001d` sugere instrução de CPU incompatível; `0xc0000005` indica acesso inválido à memória e pode ter várias causas. Falhas sem evento podem depender de host, runtime MSVC, driver de áudio ou falta de RAM; o relatório fornece pistas, não um diagnóstico definitivo. Compare o horário da falha em **Visualizador de Eventos → Logs do Windows → Aplicativo**.

O modo seguro depende de uma versão do plugin com suporte ao `NORD_SAFE_MODE`. Não substitui uma instalação Windows x64 nem garante desempenho no Toshiba, pois os `.npno` podem ocupar muito mais RAM após decodificar do que no disco. Use preferencialmente DX7/EP8 inicialmente e evite manter vários pianos grandes carregados numa sessão com apenas 2–3 GiB.
