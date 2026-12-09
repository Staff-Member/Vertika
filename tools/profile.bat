@echo off
rem Runs the speed and memory check (see profile.ps1; profile-ps1.txt is a copy of it).
set VERTIKA_TOOLS=%~dp0
if exist "%~dp0profile.ps1" (
  powershell -ExecutionPolicy Bypass -File "%~dp0profile.ps1"
) else (
  powershell -ExecutionPolicy Bypass -Command "& ([scriptblock]::Create((Get-Content -Raw '%~dp0profile-ps1.txt')))"
)
pause
