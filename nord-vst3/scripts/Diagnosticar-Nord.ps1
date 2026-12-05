# Diagnostico local para REAPER/Nord no Windows 10/11 (PowerShell 5.1+).
# Somente metadados: sem nomes de usuario, paths absolutos, serial, IP ou conteudo de projetos.
param([int]$Dias = 14)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$linhas = New-Object 'System.Collections.Generic.List[string]'
function Escrever([string]$mensagem) {
    [void]$script:linhas.Add($mensagem)
    Write-Host $mensagem
}
function Existe([string]$caminho) {
    if ([string]::IsNullOrWhiteSpace($caminho)) { return $false }
    try { return (Test-Path -LiteralPath $caminho -PathType Leaf -ErrorAction Stop) }
    catch { return $false }
}
function Arquivo([string]$nome, [string]$caminho) {
    if (Existe $caminho) {
        $tamanho = 0
        try { $tamanho = [math]::Round((Get-Item -LiteralPath $caminho -ErrorAction Stop).Length / 1MB, 1) }
        catch { Escrever "$nome : PRESENTE (tamanho indisponivel)"; return }
        Escrever "$nome : PRESENTE ($tamanho MiB)"
    }
    else { Escrever "$nome : AUSENTE" }
}
function RaizPresente([string]$nome, [string]$caminho) {
    $presente = $false
    if (-not [string]::IsNullOrWhiteSpace($caminho)) {
        try { $presente = Test-Path -LiteralPath $caminho -PathType Container -ErrorAction Stop }
        catch { $presente = $false }
    }
    if ($presente) { Escrever "$nome : pasta encontrada" }
    else { Escrever "$nome : pasta NAO encontrada" }
}

$diasEfetivos = [math]::Min(30, [math]::Max(1, $Dias))
$raiz = Split-Path -Parent $MyInvocation.MyCommand.Path
$saida = Join-Path $raiz 'Diagnostico-Nord-REAPER.txt'
Escrever 'DIAGNOSTICO NORD / REAPER x64'
Escrever 'Relatorio local sem nomes de usuario, serial, IP, nomes de projetos ou caminhos completos.'
Escrever ("Data: {0:yyyy-MM-dd HH:mm}" -f (Get-Date))
Escrever ''

Escrever '[Sistema e memoria]'
try {
    $so = Get-CimInstance -ClassName Win32_OperatingSystem -ErrorAction Stop
    Escrever ("Windows: {0} versao {1}, build {2}, {3}" -f $so.Caption, $so.Version, $so.BuildNumber, $so.OSArchitecture)
    Escrever ("RAM total visivel: {0:N0} MiB" -f ([double]$so.TotalVisibleMemorySize / 1024))
    Escrever ("RAM livre agora: {0:N0} MiB" -f ([double]$so.FreePhysicalMemory / 1024))
}
catch { Escrever 'Windows / RAM: consulta WMI indisponivel' }
try {
    $cpu = @(Get-CimInstance -ClassName Win32_Processor -ErrorAction Stop | Select-Object -First 1)[0]
    if ($null -ne $cpu) {
        Escrever ("CPU: {0}" -f ($cpu.Name -replace '[\r\n]', ''))
        Escrever ("CPU: {0} bit (hardware), {1} nucleo(s), {2} processador(es) logico(s), ate {3} MHz" -f $cpu.DataWidth, $cpu.NumberOfCores, $cpu.NumberOfLogicalProcessors, $cpu.MaxClockSpeed)
        Escrever 'CPU flags AVX/SSE4: nao disponibilizadas com confiabilidade via WMI; nao inferidas.'
    }
}
catch { Escrever 'CPU: consulta WMI indisponivel' }
try {
    $drive = [System.IO.Path]::GetPathRoot($raiz)
    $disk = New-Object System.IO.DriveInfo($drive)
    if ($disk.IsReady) {
        Escrever ("Espaco livre no pendrive/unidade do diagnostico: {0:N1} GiB" -f ($disk.AvailableFreeSpace / 1GB))
    }
}
catch { Escrever 'Espaco livre: nao foi possivel consultar' }

Escrever ''
Escrever '[Instalacao do plugin]'
$vst = Join-Path $env:CommonProgramFiles 'VST3\Nord.vst3\Contents\x86_64-win\Nord.vst3'
$clap = Join-Path $env:CommonProgramFiles 'CLAP\Nord.clap'
$vstPortable = Join-Path $raiz 'Nord.vst3\Contents\x86_64-win\Nord.vst3'
Arquivo 'Nord VST3 instalado' $vst
Arquivo 'Nord VST3 no pendrive' $vstPortable
Arquivo 'Nord CLAP instalado' $clap

Escrever ''
Escrever '[Bibliotecas sem expor caminhos completos]'
$npno = Join-Path $raiz 'Samples\NPNO'
$pads = Join-Path $raiz 'Samples\PAD'
if (-not [string]::IsNullOrWhiteSpace($env:NORD_NPNO_DIR)) { $npno = $env:NORD_NPNO_DIR }
if (-not [string]::IsNullOrWhiteSpace($env:NORD_PAD_DIR)) { $pads = $env:NORD_PAD_DIR }
RaizPresente 'NPNO' $npno
RaizPresente 'PAD' $pads
foreach ($arquivo in @(
    'DX7 FullTines Lrg 6.0.npno',
    'EP8 Nefertiti XL 6.2.npno',
    'Black Upright Lrg 6.1.npno',
    'Felt Upright XL 6.2.npno'
)) {
    Arquivo "NPNO $arquivo" (Join-Path $npno $arquivo)
}
foreach ($arquivo in @(
    'Warm Pad 1_NLA1 CL 4.1.nsmp4',
    'Super M Pad_CL 4.1.nsmp4',
    'bells-sf2\Fantasia-Bells-Premium.sfz',
    'bells-sf2\Fantasia-Bells-Classic.sfz',
    'sf2-extra\Ambiance-1-Pad.sfz',
    'sf2-extra\Nord-Black-Upright.sfz',
    'sf2-extra\Hammond-Organ.sfz'
)) {
    Arquivo "PAD $arquivo" (Join-Path $pads $arquivo)
}
if ([string]::IsNullOrWhiteSpace($env:NORD_NPNO_PATH)) {
    Escrever 'NORD_NPNO_PATH: nao definido nesta sessao'
}
else {
    # Mostra so o nome padronizado da biblioteca, jamais o caminho de usuario.
    Escrever ("NORD_NPNO_PATH: definido; arquivo existe = {0}" -f (Existe $env:NORD_NPNO_PATH))
}
Escrever ("NORD_SAFE_MODE: {0}" -f ($(if ($env:NORD_SAFE_MODE -eq '1') { '1' } else { 'nao forçado nesta sessao' })))

Escrever ''
Escrever '[REAPER em execucao]'
try {
    $processos = @(Get-Process -Name 'reaper' -ErrorAction SilentlyContinue)
    Escrever ("Instancias: {0}" -f $processos.Count)
    foreach ($processo in $processos | Select-Object -First 4) {
        Escrever ("REAPER memoria privada: {0:N0} MiB" -f ([double]$processo.PrivateMemorySize64 / 1MB))
    }
}
catch { Escrever 'Processos REAPER: nao foi possivel consultar' }

Escrever ''
Escrever ("[Falhas de REAPER nos ultimos {0} dias - event viewer Application]" -f $diasEfetivos)
$achados = 0
try {
    $eventos = @(Get-WinEvent -FilterHashtable @{
        LogName='Application'; Id=1000,1001,1002; StartTime=(Get-Date).AddDays(-$diasEfetivos)
    } -MaxEvents 300 -ErrorAction Stop)
    foreach ($evento in $eventos) {
        if ($achados -ge 10) { break }
        $aplicacao = ''
        $modulo = ''
        $codigo = ''
        if ($evento.Id -eq 1000) {
            try {
                [xml]$xml = $evento.ToXml()
                $dados = @($xml.Event.EventData.Data | ForEach-Object { [string]$_.'#text' })
                if ($dados.Count -gt 0) { $aplicacao = [System.IO.Path]::GetFileName($dados[0]) }
                if ($dados.Count -gt 3) { $modulo = [System.IO.Path]::GetFileName($dados[3]) }
                if ($dados.Count -gt 6) { $codigo = $dados[6] }
            }
            catch { continue }
        }
        else {
            # Filtrar sem gravar a mensagem, pois contem paths, nomes e IDs privados.
            if ($evento.Message -match '(?i)reaper(\.exe)?|Nord\.vst3|Nord\.clap') {
                $aplicacao = 'REAPER (mensagem redigida)'
                $modulo = 'nao informado'
                $codigo = 'nao informado'
            }
        }
        if ($aplicacao -notmatch '(?i)reaper|Nord\.vst3|Nord\.clap' -and $modulo -notmatch '(?i)Nord\.vst3|Nord\.clap') {
            continue
        }
        $achados++
        Escrever ("Evento {0} | {1:yyyy-MM-dd HH:mm} | app={2} | modulo={3} | codigo={4}" -f $evento.Id, $evento.TimeCreated, $aplicacao, $modulo, $codigo)
    }
}
catch {
    Escrever 'Eventos indisponiveis (ou nenhum evento Application Error recente).'
}
if ($achados -eq 0) { Escrever 'Nenhum registro de falha REAPER encontrado nesse periodo.' }

Escrever ''
Escrever '[Interpretacao dos codigos mais frequentes]'
Escrever '0xc000001d: instrucao ilegal; verificar compatibilidade da CPU/build.'
Escrever '0xc0000005: acesso invalido a memoria; varias causas possiveis.'
Escrever '0xc0000017: memoria insuficiente; verificar RAM livre e bancos carregados.'
Escrever '0xc0000409: encerramento de seguranca; modulo da falha ajuda a investigar.'
Escrever 'Se nao houver evento, abra Visualizador de Eventos > Logs do Windows > Aplicativo.'
Escrever 'Compare abrir REAPER sozinho, depois Nord em projeto novo vazio.'
Escrever ''
Escrever 'Este arquivo nao inclui senhas, nomes de usuario, enderecos, serial ou conteudo MIDI/projeto.'

try {
    [System.IO.File]::WriteAllLines($saida, $linhas.ToArray(), (New-Object System.Text.UTF8Encoding($false)))
    Write-Host 'Relatorio salvo como Diagnostico-Nord-REAPER.txt ao lado deste script.' -ForegroundColor Green
}
catch {
    Write-Host 'Sem permissao para gravar neste pendrive. Salve a saida exibida na tela.' -ForegroundColor Yellow
    exit 1
}
