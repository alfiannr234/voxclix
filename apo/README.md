# VoxClix Experimental Windows APO Module

`voxclix_apo.cpp` adalah modul eksperimental **Audio Processing Object (APO)** berbasis C++20 COM untuk menyuntikkan sinyal soundboard langsung ke pipeline driver mikrofon Windows melalui shared memory (`Local\VoxClixApoAudioRing`) tanpa virtual audio cable.

## Prasyarat Build & Instalasi
1. **Visual Studio 2022 / MSVC Build Tools** (x64)
2. **Windows SDK** dan **Windows Driver Kit (WDK)** (menyediakan `audioenginebaseapo.h` dan `audiobaseprocessingobject.lib`)
3. **CMake 3.22+**
4. Hak akses **Administrator** untuk mendaftarkan COM DLL (`regsvr32`) dan mengaitkan CLSID `{9B8C2F40-7C1D-4D62-A4E9-5F883B1201A0}` pada registry Audio Endpoint Effects (`FXProperties`).

## Perintah Build (Developer Command Prompt for VS / x64)
```powershell
cmake -B build -G "Visual Studio 17 2022" -A x64
cmake --build build --config Release
```
