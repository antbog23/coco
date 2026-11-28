$ErrorActionPreference = 'Stop'

$projectRoot = Split-Path -Parent $PSScriptRoot
$python = Join-Path $projectRoot '.venv\Scripts\python.exe'

if (-not (Test-Path -LiteralPath $python)) {
	throw 'Python environment not found. Run: uv sync --python 3.12 --no-dev --no-install-project --locked'
}

$envFile = Join-Path $projectRoot '.env'
# Security settings come from .env (see docs/SECURITY-CONFIG.md). Only when .env
# does not decide WEBUI_AUTH do we keep the old local-dev default (no login).
if (-not ((Test-Path -LiteralPath $envFile) -and (Select-String -LiteralPath $envFile -Pattern '^\s*WEBUI_AUTH\s*=' -Quiet))) {
	Write-Warning 'WEBUI_AUTH is not set in .env: starting WITHOUT login. Add WEBUI_AUTH=true to require sign-in.'
	$env:WEBUI_AUTH = 'False'
}
Set-Location (Join-Path $projectRoot 'backend')
& $python -m uvicorn open_webui.main:app --host 127.0.0.1 --port 8081 --reload --env-file ..\.env
