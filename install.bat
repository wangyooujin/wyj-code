@echo off
setlocal

REM wyj-code installer for Windows.
REM Usage: double-click in the extracted folder, or run install.bat in a terminal.
REM Keep this file pure ASCII + CRLF. Chinese UTF-8 text in a .bat breaks cmd.exe
REM parsing on the default codepage (e.g. "'...' is not recognized" errors), even
REM after chcp 65001.

set "BINARY=wyj-code.exe"
set "SRC=%~dp0%BINARY%"
set "DEST_DIR=%USERPROFILE%\.wyj-code\bin"
set "DEST=%DEST_DIR%\%BINARY%"

if not exist "%SRC%" (
    echo [ERROR] %SRC% not found. Make sure install.bat and %BINARY% are in the same folder.
    exit /b 1
)

if not exist "%DEST_DIR%" mkdir "%DEST_DIR%"
if not exist "%DEST_DIR%" (
    echo [ERROR] Failed to create install directory: %DEST_DIR%
    exit /b 1
)

copy /Y "%SRC%" "%DEST%" >nul
if errorlevel 1 (
    echo [ERROR] Failed to copy %BINARY%. Close any running wyj-code.exe and try again.
    exit /b 1
)

echo Installed: %DEST%
"%DEST%" --version
if errorlevel 1 (
    echo [WARN] wyj-code.exe could not run.
    echo        If Windows reports "Device Guard" or "AppLocker" policy blocking it,
    echo        ask your IT administrator to allow this program on this machine.
    exit /b 1
)

REM Append to the user PATH via PowerShell/.NET Environment instead of setx:
REM setx rewrites the merged system+user PATH, can truncate at 1024 chars, and is
REM not idempotent. Pass the path through an environment variable to avoid quote
REM issues from usernames/paths.
set "WYJ_BIN_DIR=%DEST_DIR%"
powershell -NoProfile -ExecutionPolicy Bypass -Command "$dest = $env:WYJ_BIN_DIR; $cur = [Environment]::GetEnvironmentVariable('Path','User'); if ([string]::IsNullOrEmpty($cur)) { $cur = '' }; $items = @($cur -split ';' | Where-Object { $_ -ne '' }); if ($items -notcontains $dest) { $new = ($items + $dest) -join ';'; [Environment]::SetEnvironmentVariable('Path', $new, 'User'); Write-Host ('Added ' + $dest + ' to the user PATH. Reopen the terminal to use wyj-code.') } else { Write-Host 'Install directory is already in user PATH.' }"
if errorlevel 1 (
    echo [WARN] Failed to update user PATH. Add %DEST_DIR% to PATH manually.
)

echo.
echo Next steps:
echo   setx WYJ_CODE_API_KEY sk-...    (or write %USERPROFILE%\.wyj-code\config.toml)
echo   Open a new terminal and run: wyj-code

endlocal
