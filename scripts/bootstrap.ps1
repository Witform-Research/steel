param(
    [string]$Stl0 = "target/release/stl.exe",
    [string]$Source = "bootstrap/steel/main.stl",
    [string]$OutputDirectory = "build/bootstrap"
)

$ErrorActionPreference = "Stop"
$Stl0 = [System.IO.Path]::GetFullPath($Stl0)
$Source = [System.IO.Path]::GetFullPath($Source)
$OutputDirectory = [System.IO.Path]::GetFullPath($OutputDirectory)
$Stl1 = Join-Path $OutputDirectory "stl1.exe"
$Stl2 = Join-Path $OutputDirectory "stl2.exe"
$Stl3 = Join-Path $OutputDirectory "stl3.exe"

if (-not (Test-Path -LiteralPath $Stl0 -PathType Leaf)) {
    throw "Stage 0 compiler not found: $Stl0"
}
if (-not (Test-Path -LiteralPath $Source -PathType Leaf)) {
    throw "Bootstrap source not found: $Source"
}
New-Item -ItemType Directory -Force -Path $OutputDirectory | Out-Null

& $Stl0 build $Source --target native -O2 --deterministic -o $Stl1
if ($LASTEXITCODE -ne 0) {
    throw "Stage 0 failed to produce Stage 1 (exit $LASTEXITCODE)"
}
& $Stl1 build $Source --target native -O2 --deterministic -o $Stl2
if ($LASTEXITCODE -ne 0) {
    throw "Stage 1 failed to produce Stage 2 (exit $LASTEXITCODE)"
}
& $Stl2 build $Source --target native -O2 --deterministic -o $Stl3
if ($LASTEXITCODE -ne 0) {
    throw "Stage 2 failed to produce Stage 3 (exit $LASTEXITCODE)"
}

$Hash1 = (Get-FileHash -LiteralPath $Stl1 -Algorithm SHA256).Hash
$Hash2 = (Get-FileHash -LiteralPath $Stl2 -Algorithm SHA256).Hash
$Hash3 = (Get-FileHash -LiteralPath $Stl3 -Algorithm SHA256).Hash
"stl1  $Hash1"
"stl2  $Hash2"
"stl3  $Hash3"
if ($Hash1 -ne $Hash2) {
    throw "Stage 1 and Stage 2 differ: determinism gate failed"
}
if ($Hash2 -ne $Hash3) {
    throw "Stage 2 and Stage 3 differ: steady-state gate failed"
}
"Bootstrap determinism verified."
