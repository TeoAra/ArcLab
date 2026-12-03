# ArcLab VI for the Intel Arc B580

The Windows launcher uses the Series S profile tested with VIctory Arc B580
Vulkan v2.3. Put the launcher next to that build's `victory.exe`, `d3d12.dll`,
`d3d12core.dll` and `dxgi.dll` in a dedicated directory. Select the local
title executable in the launcher.

- **Gioca** opens the game using its existing caches.
- **Precompila e gioca** translates the shader archive, executable and adjacent
  DLLs, then warms the pipelines marked as used by earlier runs. It opens the
  game after both commands finish successfully.
- **Apri log** opens the session directory under `%LOCALAPPDATA%\ArcLab\vulkan-logs`.
  The runtime also writes its own game log under `%LOCALAPPDATA%\victory\logs`.

Build the Windows launcher from the repository root in PowerShell.

```powershell
$compiler = Join-Path $env:WINDIR 'Microsoft.NET\Framework64\v4.0.30319\csc.exe'
& $compiler /nologo /target:winexe /platform:x64 /optimize+ '/out:ArcLab VI Vulkan.exe' /reference:System.Drawing.dll /reference:System.Windows.Forms.dll launcher\ArcLabVulkan.cs
```

In the recorded B580 run, 25,758 shaders were available in the cache and 227
were refused by translation. The runtime catalogued 93,655 pipeline
descriptions, and all 41 selected previously used pipelines prepared in
advance. Some mesh pipelines still fail at game time. Their pixel shaders
require 64-bit typed atomics, which this VKD3D configuration does not expose
on the test machine. Shader preparation and this backend restriction have
separate effects.
