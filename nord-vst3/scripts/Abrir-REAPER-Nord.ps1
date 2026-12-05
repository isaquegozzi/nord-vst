# Inicializador portátil para o pendrive Nord-Windows-Test.
# Defina caminhos apenas nesta sessão: nenhuma configuração do Windows muda.
param(
    [switch]$ModoSeguro,
    [ValidateSet('auto', 'felt', 'black', 'ep8', 'dx7')]
    [string]$PianoInicial = 'auto'
)
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $MyInvocation.MyCommand.Path
$pianos = Join-Path $root 'Samples\NPNO'
$pads = Join-Path $root 'Samples\PAD'

if (-not (Test-Path -LiteralPath (Join-Path $pads 'bells-sf2\Fantasia-Bells-Premium.sfz'))) {
    Write-Host "Fantasia Bells nao encontrado: $pads" -ForegroundColor Red
    exit 1
}

# REAPER may forward requests to an already running process, which would not
# inherit these temporary sample-library environment variables.
if (Get-Process -Name 'reaper' -ErrorAction SilentlyContinue) {
    Write-Host 'Feche COMPLETAMENTE o REAPER antes de iniciar pelo pendrive.' -ForegroundColor Yellow
    exit 1
}

# A 2–3 GiB Toshiba should open a new project on the smaller DX7 library.
# This only selects the *initial* instrument; saved REAPER projects restore
# their saved piano choices. The plugin also detects <4 GiB RAM itself.
$ramGiB = $null
try {
    $memoryBytes = (Get-CimInstance Win32_ComputerSystem -ErrorAction Stop).TotalPhysicalMemory
    if ($memoryBytes) { $ramGiB = [double]$memoryBytes / 1GB }
}
catch {
    Write-Host 'Nao foi possivel consultar a RAM; usando a selecao normal.' -ForegroundColor Yellow
}
$bankNames = @{
    felt = 'Felt Upright XL 6.2.npno'
    black = 'Black Upright Lrg 6.1.npno'
    ep8 = 'EP8 Nefertiti XL 6.2.npno'
    dx7 = 'DX7 FullTines Lrg 6.0.npno'
}
if ($PianoInicial -eq 'auto') {
    if ($ModoSeguro -or ($null -ne $ramGiB -and $ramGiB -lt 4.0)) {
        $PianoInicial = 'dx7'
    }
    else {
        $PianoInicial = 'felt'
    }
}
$prioridade = @($PianoInicial, 'dx7', 'ep8', 'black', 'felt') | Select-Object -Unique
$nomeBanco = $null
foreach ($chave in $prioridade) {
    if (Test-Path -LiteralPath (Join-Path $pianos $bankNames[$chave]) -PathType Leaf) {
        $nomeBanco = $bankNames[$chave]
        break
    }
}
if (-not $nomeBanco) {
    Write-Host 'Nenhum NPNO inicial disponivel em Samples\NPNO (Felt, Black, EP8 ou DX7).' -ForegroundColor Red
    exit 1
}
$env:NORD_NPNO_DIR = $pianos
$env:NORD_PAD_DIR = $pads
$env:NORD_NPNO_PATH = Join-Path $pianos $nomeBanco
if ($ModoSeguro) {
    $env:NORD_SAFE_MODE = '1'
    Write-Host 'Modo seguro Nord ativado para esta sessao.' -ForegroundColor Yellow
}
if ($null -ne $ramGiB) {
    Write-Host ('RAM fisica: {0:N1} GiB' -f $ramGiB)
    if ($ramGiB -lt 4.0) {
        Write-Host 'Pouca RAM: use uma faixa de cada vez e prefira DX7/EP8 no inicio.' -ForegroundColor Yellow
    }
}
Write-Host "Banco inicial: $nomeBanco"

$candidates = @(
    (Join-Path $env:ProgramFiles 'REAPER (x64)\reaper.exe'),
    (Join-Path $env:ProgramFiles 'REAPER\reaper.exe'),
    (Join-Path $env:ProgramFiles 'REAPER (x64)\REAPER.exe')
)
$reaper = $candidates | Where-Object { Test-Path -LiteralPath $_ } | Select-Object -First 1
if (-not $reaper) {
    Write-Host 'Nao localizei o REAPER. Informe o caminho completo para reaper.exe:' -ForegroundColor Yellow
    $reaper = Read-Host 'Caminho'
}
if (-not (Test-Path -LiteralPath $reaper)) {
    Write-Host "REAPER nao encontrado: $reaper" -ForegroundColor Red
    exit 1
}
Write-Host "Carregando REAPER com Nord / Fantasia Bells..."
Write-Host "Pianos: $pianos"
Write-Host "Pads: $pads"
& $reaper
