@echo off
rem Starts Vertika (one folder up) and records scroll input and movement
rem to scroll-trace.txt next to vertika.exe.
set VERTIKA_TRACE=%~dp0..\scroll-trace.txt
start "" "%~dp0..\vertika.exe"
