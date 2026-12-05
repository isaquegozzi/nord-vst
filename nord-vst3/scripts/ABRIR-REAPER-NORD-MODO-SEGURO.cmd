@echo off
title Nord - REAPER Modo Seguro (Toshiba)
powershell.exe -NoProfile -ExecutionPolicy Bypass -File "%~dp0Abrir-REAPER-Nord.ps1" -ModoSeguro
if errorlevel 1 pause
