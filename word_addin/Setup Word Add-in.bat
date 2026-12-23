@echo off
setlocal
cd /d "%~dp0\.."

echo.
echo ============================================================
echo   IterLit Cite - Microsoft Word Add-in One-Time Setup
echo ============================================================
echo.

where python >nul 2>nul
if %ERRORLEVEL%==0 (
    python "word_addin\setup_word_addin.py" %*
    goto :done
)

where py >nul 2>nul
if %ERRORLEVEL%==0 (
    py -3 "word_addin\setup_word_addin.py" %*
    goto :done
)

echo [ERROR] Python 3 was not found on PATH.
echo Tip: You can also set up IterLit Cite in one click inside the
echo      IterLit desktop app ^(Settings ^> Microsoft Word Add-in^)
echo      with no Python installation required.

:done
echo.
pause
