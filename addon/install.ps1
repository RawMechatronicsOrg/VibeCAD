# Links this folder into FreeCAD's user Mod folder as "VibeCAD", so FreeCAD loads the addon
# from the repository (edits apply on FreeCAD's next start). Run it once:
#     powershell -ExecutionPolicy Bypass -File addon\install.ps1
# It links into the newest FreeCAD user folder of 26.3 or later (%APPDATA%\FreeCAD\v26-3, ...);
# -FreeCadUserDir names another. -Remove takes the link away again; the repository is left as
# it is.
param([switch]$Remove, [string]$FreeCadUserDir = "")

$ErrorActionPreference = "Stop"
if (-not $FreeCadUserDir) {
    $root = Join-Path $env:APPDATA "FreeCAD"
    $newest = Get-ChildItem $root -Directory -ErrorAction SilentlyContinue |
        Where-Object { $_.Name -match '^v(\d+)-(\d+)$' } |
        ForEach-Object { [pscustomobject]@{ Dir = $_.FullName; Version = [version]("{0}.{1}" -f $Matches[1], $Matches[2]) } } |
        Where-Object { $_.Version -ge [version]"26.3" } |
        Sort-Object Version -Descending | Select-Object -First 1
    $FreeCadUserDir = if ($newest) { $newest.Dir } else { Join-Path $root "v26-3" }
}
$mods = Join-Path $FreeCadUserDir "Mod"
$link = Join-Path $mods "VibeCAD"
$item = Get-Item $link -ErrorAction SilentlyContinue
if ($Remove) {
    if ($item -and $item.LinkType) { $item.Delete(); "Removed $link" } elseif ($item) { throw "$link is a real folder, not the link this script makes; left alone" } else { "Nothing at $link" }
    return
}
if ($item) {
    if ($item.LinkType -and ($item.Target -eq $PSScriptRoot)) { "Already linked: $link -> $PSScriptRoot"; return }
    throw "$link exists already (another VibeCAD addon?); remove it first"
}
New-Item -ItemType Directory -Force $mods | Out-Null
New-Item -ItemType Junction -Path $link -Target $PSScriptRoot | Out-Null
"Linked $link -> $PSScriptRoot. Start FreeCAD; Tools -> VibeCAD agent shows the agent's panel."
