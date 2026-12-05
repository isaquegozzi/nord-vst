@echo off
title Nord - Teste Windows
powershell.exe -NoProfile -ExecutionPolicy Bypass -File "%~dp0Abrir-REAPER-Nord.ps1"
if errorlevel 1 pause
