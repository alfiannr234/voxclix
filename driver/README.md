# VoxClix Virtual Audio Cable Driver (`driver/`)

Modul driver kernel Windows (WDM / PortCls **WaveRT**) milik **VoxClix** yang menciptakan sepasang endpoint audio virtual secara langsung di sistem operasi:

- **Playback (Render):** `VoxClix Cable Input` (menerima hasil campuran mikrofon + soundboard dari VoxClix)
- **Recording (Capture):** `VoxClix Cable Output` (muncul sebagai mikrofon virtual untuk Zoom, Google Meet, Discord, dan otomatis dipilih oleh fitur Auto-Switch Default Mic)

Kedua endpoint dihubungkan secara internal melalui ring buffer lock-free SPSC (`VoxClixLoopbackRing` pada [ring_loopback.h](ring_loopback.h)) di NonPagedPool tanpa alokasi dinamis pada level DPC.

## Struktur File
- `voxclix_vac.inf` : Manifest instalasi perangkat `ROOT\VoxClixVirtualAudioCable` (Windows 10/11 x64).
- `ring_loopback.h` : Lock-free stereo 48 kHz SPSC loopback ring buffer.
- `voxclix_vac.h` & `voxclix_vac.cpp` : Implementasi PortCls WaveRT miniport (`Render` & `Capture`) dan DPC loopback pump.
- `voxclix_vac.vcxproj` : Proyek MSBuild Visual Studio 2022 + WDK 10.
- `build_driver.ps1` : Skrip otomatis kompilasi, pembuatan `.cat`, dan penandatanganan digital.
- `test_ring_loopback.cpp` : Pengujian user-mode untuk memverifikasi akurasi `VoxClixLoopbackRing`.

## Prasyarat Build Driver `.sys`
1. **Visual Studio 2022** dengan workload *Desktop development with C++* (MSVC x64)
2. **Windows SDK 10/11** dan **Windows Driver Kit (WDK 10/11)**

## Cara Build & Integrasi ke VoxClix
Jalankan di PowerShell:
```powershell
.\driver\build_driver.ps1 -Configuration Release
```
Hasil paket (`voxclix_vac.sys`, `voxclix_vac.inf`, dan `voxclix_vac.cat`) akan diletakkan otomatis di `driver\dist\x64\`. Setelah tersedia, buka **VoxClix > Settings > Driver Virtual Audio Cable** untuk memasang atau menghapusnya langsung dari dalam aplikasi.

## Catatan Penandatanganan Windows 11 x64
Windows 10/11 64-bit memberlakukan *Driver Signature Enforcement*:
- **Distribusi Publik:** Wajib ditandatangani menggunakan sertifikat **EV Code Signing** dan diajukan ke **Microsoft Hardware Dev Center (WHQL Attestation Signing)**.
- **Pengujian Internal / Developer:** Bisa ditandatangani memakai test certificate (`-CertThumbprint`), tetapi hanya dapat dimuat pada PC yang mengaktifkan *Test Signing Mode*.
- **Solusi Instan Tanpa WDK / Tanpa Test Mode:** VoxClix juga menyertakan tombol **Pasang Driver WHQL (1-Klik)** di menu Settings yang otomatis mengambil dan menjalankan installer resmi bertanda tangan WHQL langsung dari dalam aplikasi.
