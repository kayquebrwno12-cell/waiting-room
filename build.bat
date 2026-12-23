@echo off
cd /d "%~dp0"
where cargo >nul 2>nul || (echo Instale o Rust: https://rustup.rs & pause & exit /b 1)
where cmake >nul 2>nul || (echo Instale o CMake: winget install Kitware.CMake  ^(e reabra este terminal^) & pause & exit /b 1)
cargo build --release || (pause & exit /b 1)
echo.
echo Pronto: target\release\waiting-room.exe
pause
