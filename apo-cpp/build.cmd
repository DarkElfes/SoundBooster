@echo off
rem Builds SoundBoosterApo.dll (C++/ATL, static CRT) and runs the APO test.
rem Usage: build.cmd <output dir>   (VSINSTALL = Visual Studio path, set by build.ps1)
setlocal
set "OUT=%~1"
if "%OUT%"=="" set "OUT=%~dp0..\target\release"
if not defined VSINSTALL (echo VSINSTALL is not set - run build.ps1 & exit /b 1)
call "%VSINSTALL%\VC\Auxiliary\Build\vcvars64.bat" >nul || exit /b 1
if not exist "%OUT%" mkdir "%OUT%"
set "OBJ=%OUT%\apo-obj"
if not exist "%OBJ%" mkdir "%OBJ%"
set CFLAGS=/nologo /std:c++17 /O2 /MT /EHsc /W3 /DUNICODE /D_UNICODE /DNDEBUG /utf-8

cl %CFLAGS% /D_USRDLL /D_WINDLL /LD "%~dp0SoundBoosterApo.cpp" /Fo"%OBJ%\\" /Fe"%OUT%\SoundBoosterApo.dll" ^
   /link /DEF:"%~dp0SoundBoosterApo.def" ole32.lib advapi32.lib || exit /b 1

cl %CFLAGS% "%~dp0test_apo.cpp" /Fo"%OBJ%\\" /Fe"%OBJ%\test_apo.exe" /link ole32.lib || exit /b 1
"%OBJ%\test_apo.exe" "%OUT%\SoundBoosterApo.dll" || (echo APO TEST FAILED & exit /b 1)
exit /b 0
