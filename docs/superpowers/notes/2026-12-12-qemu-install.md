# QEMU no Windows (nota de instalação, 2026-12-12)

`scripts/windows/boot.ps1` procura `qemu-system-x86_64.exe` nesta ordem:
`%LOCALAPPDATA%\Programs\qemu`, `C:\tools\qemu`, `<repo>\build\qemu`,
`%USERPROFILE%\tools\qemu`, e então o PATH.

Sem admin, a fonte portátil é https://qemu.weilnetz.de/w64/ —
baixar o `qemu-w64-setup-*.exe` mais recente e instalar com:

```powershell
Start-Process -Wait -ArgumentList "/S", "/D=C:\Users\<user>\tools\qemu" -FilePath .\qemu-w64-setup-*.exe
```

Alternativa se o instalador exigir elevação: extrair o zip portátil da mesma
página para `tools\qemu` dentro do repo (ignorada pelo git via `build\`).

Sem KVM no Windows, o boot roda em TCG (lento): timeouts de 600–900 s são
esperados no harness. `-cpu IvyBridge` emula o i5-3570 (sem AVX2/SMAP/INVPCID;
com x2APIC, TSC-deadline, XSAVEOPT e PCID).
