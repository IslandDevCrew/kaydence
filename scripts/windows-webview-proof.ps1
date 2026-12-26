[CmdletBinding()]
param(
  [string] $ExecutablePath,
  [string] $OutputDirectory,
  [ValidateRange(15, 300)]
  [int] $TimeoutSeconds = 90
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path
if ([string]::IsNullOrWhiteSpace($ExecutablePath)) {
  $ExecutablePath = Join-Path $repoRoot "target\release\kaydence.exe"
}
if ([string]::IsNullOrWhiteSpace($OutputDirectory)) {
  $OutputDirectory = Join-Path $repoRoot "target\windows-webview-proof"
}

$ExecutablePath = [System.IO.Path]::GetFullPath($ExecutablePath)
$OutputDirectory = [System.IO.Path]::GetFullPath($OutputDirectory)
$null = New-Item -ItemType Directory -Force -Path $OutputDirectory

Add-Type -AssemblyName System.Drawing
Add-Type -AssemblyName UIAutomationClient
Add-Type -AssemblyName UIAutomationTypes

Add-Type @"
using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;
using System.Text;

public static class NativeWindowProof {
    [StructLayout(LayoutKind.Sequential)]
    public struct RECT {
        public int Left;
        public int Top;
        public int Right;
        public int Bottom;
    }

    [StructLayout(LayoutKind.Sequential)]
    public struct POINT {
        public int X;
        public int Y;
    }

    [DllImport("user32.dll", SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    public static extern bool GetClientRect(IntPtr hWnd, out RECT lpRect);

    [DllImport("user32.dll", SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    public static extern bool GetWindowRect(IntPtr hWnd, out RECT lpRect);

    [DllImport("user32.dll", SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    public static extern bool ClientToScreen(IntPtr hWnd, ref POINT lpPoint);

    [DllImport("user32.dll", SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    public static extern bool MoveWindow(
        IntPtr hWnd,
        int X,
        int Y,
        int nWidth,
        int nHeight,
        bool bRepaint
    );

    [DllImport("user32.dll")]
    [return: MarshalAs(UnmanagedType.Bool)]
    public static extern bool ShowWindowAsync(IntPtr hWnd, int nCmdShow);

    [DllImport("user32.dll")]
    [return: MarshalAs(UnmanagedType.Bool)]
    public static extern bool SetForegroundWindow(IntPtr hWnd);

    [DllImport("user32.dll")]
    public static extern IntPtr GetForegroundWindow();

    private delegate bool VisitChild(IntPtr child, IntPtr data);

    [DllImport("user32.dll")]
    private static extern bool EnumChildWindows(IntPtr parent, VisitChild visit, IntPtr data);

    [DllImport("user32.dll")]
    public static extern bool IsChild(IntPtr parent, IntPtr child);

    [DllImport("user32.dll", CharSet = CharSet.Unicode)]
    private static extern int GetClassName(IntPtr child, StringBuilder name, int size);

    public static string ClassName(IntPtr child) {
        var buffer = new StringBuilder(256);
        GetClassName(child, buffer, buffer.Capacity);
        return buffer.ToString();
    }

    // A null parent would traverse the desktop. Only accept the verified
    // Kaydence window and look for WebView2 children underneath that HWND.
    public static IntPtr[] WebViews(IntPtr parent) {
        if (parent == IntPtr.Zero) throw new ArgumentException("Missing app window");
        var views = new List<IntPtr>();
        EnumChildWindows(parent, (child, _) => {
            if (ClassName(child).StartsWith("Chrome_", StringComparison.Ordinal))
                views.Add(child);
            return views.Count < 32;
        }, IntPtr.Zero);
        return views.ToArray();
    }

    [DllImport("user32.dll")]
    [return: MarshalAs(UnmanagedType.Bool)]
    public static extern bool SetProcessDpiAwarenessContext(IntPtr value);
}
"@

function Get-SourceHashes {
  $hashes = [ordered]@{}
  $sourceFiles = @(
    "apps/desktop/src/App.tsx",
    "apps/desktop/src/components/NavRail.tsx",
    "apps/desktop/src/components/CapsuleHud.tsx",
    "apps/desktop/src/components/SpeechModel.tsx",
    "apps/desktop/src/components/MicrophonePicker.tsx",
    "apps/desktop/src/views/HomeView.tsx",
    "apps/desktop/src/views/LexiconView.tsx",
    "apps/desktop/src/views/DoctorView.tsx",
    "apps/desktop/src/views/ConductorGateView.tsx",
    "apps/desktop/src/views/HistorySettingsView.tsx",
    "apps/desktop/src/styles.css"
  )

  foreach ($relativePath in $sourceFiles) {
    $path = Join-Path $repoRoot $relativePath
    if (Test-Path -LiteralPath $path) {
      $hashes[$relativePath] = (Get-FileHash -Algorithm SHA256 -LiteralPath $path).Hash.ToLowerInvariant()
    }
  }
  return $hashes
}

function Get-HostFacts {
  $os = $null
  $computer = $null
  try { $os = Get-CimInstance Win32_OperatingSystem } catch { }
  try { $computer = Get-CimInstance Win32_ComputerSystem } catch { }

  $osCaption = if ($null -ne $os) { $os.Caption } else { [System.Environment]::OSVersion.VersionString }
  $osVersion = if ($null -ne $os) { $os.Version } else { [System.Environment]::OSVersion.Version.ToString() }
  $osBuild = if ($null -ne $os) { $os.BuildNumber } else { $null }
  $manufacturer = if ($null -ne $computer) { $computer.Manufacturer } else { $null }
  $model = if ($null -ne $computer) { $computer.Model } else { $null }

  return [ordered]@{
    os_caption = $osCaption
    os_version = $osVersion
    os_build = $osBuild
    architecture = [System.Runtime.InteropServices.RuntimeInformation]::OSArchitecture.ToString()
    manufacturer = $manufacturer
    model = $model
    user_interactive = [System.Environment]::UserInteractive
    session_id = [System.Diagnostics.Process]::GetCurrentProcess().SessionId
    session_name = $env:SESSIONNAME
    runner_name = $env:RUNNER_NAME
    runner_os = $env:RUNNER_OS
    runner_arch = $env:RUNNER_ARCH
    runner_image = $env:ImageOS
    uia_apartment = [Threading.Thread]::CurrentThread.GetApartmentState().ToString()
    uia_host = $PSVersionTable.PSVersion.ToString()
  }
}

function Wait-NativeWindow {
  param(
    [System.Diagnostics.Process] $Process,
    [int] $Timeout
  )

  $deadline = [DateTime]::UtcNow.AddSeconds($Timeout)
  while ([DateTime]::UtcNow -lt $deadline) {
    if ($Process.HasExited) {
      throw "The desktop process exited before exposing a native window (exit $($Process.ExitCode))."
    }
    $Process.Refresh()
    if ($Process.MainWindowHandle -ne [IntPtr]::Zero -and $Process.MainWindowTitle -ceq "Kaydence") {
      return $Process.MainWindowHandle
    }
    Start-Sleep -Milliseconds 250
  }
  throw "Timed out after $Timeout seconds waiting for the native desktop window."
}

function Get-WindowMetrics {
  param([IntPtr] $WindowHandle)

  $client = [NativeWindowProof+RECT]::new()
  $window = [NativeWindowProof+RECT]::new()
  if (-not [NativeWindowProof]::GetClientRect($WindowHandle, [ref] $client)) {
    throw "GetClientRect failed with Win32 error $([Runtime.InteropServices.Marshal]::GetLastWin32Error())."
  }
  if (-not [NativeWindowProof]::GetWindowRect($WindowHandle, [ref] $window)) {
    throw "GetWindowRect failed with Win32 error $([Runtime.InteropServices.Marshal]::GetLastWin32Error())."
  }

  return [pscustomobject]@{
    ClientWidth = $client.Right - $client.Left
    ClientHeight = $client.Bottom - $client.Top
    WindowX = $window.Left
    WindowY = $window.Top
    WindowWidth = $window.Right - $window.Left
    WindowHeight = $window.Bottom - $window.Top
  }
}

function Resize-NativeClient {
  param(
    [IntPtr] $WindowHandle,
    [int] $Width,
    [int] $Height
  )

  for ($attempt = 0; $attempt -lt 3; $attempt += 1) {
    $metrics = Get-WindowMetrics -WindowHandle $WindowHandle
    $frameWidth = $metrics.WindowWidth - $metrics.ClientWidth
    $frameHeight = $metrics.WindowHeight - $metrics.ClientHeight
    $outerWidth = $Width + $frameWidth
    $outerHeight = $Height + $frameHeight
    if (-not [NativeWindowProof]::MoveWindow($WindowHandle, 32, 32, $outerWidth, $outerHeight, $true)) {
      throw "MoveWindow failed with Win32 error $([Runtime.InteropServices.Marshal]::GetLastWin32Error())."
    }
    Start-Sleep -Milliseconds 300
    $resized = Get-WindowMetrics -WindowHandle $WindowHandle
    if ($resized.ClientWidth -eq $Width -and $resized.ClientHeight -eq $Height) {
      return $resized
    }
  }

  $final = Get-WindowMetrics -WindowHandle $WindowHandle
  throw "Native client is $($final.ClientWidth)x$($final.ClientHeight); expected ${Width}x${Height}."
}

function Get-ViewElements {
  param([IntPtr] $WindowHandle)

  # The WebView2 accessibility provider can live on a child HWND even
  # when the UIA bridge for the outer window reports zero descendants.
  # Query all of those providers. Never fall back to the desktop.
  $appProcess.Refresh()
  if ($WindowHandle -eq [IntPtr]::Zero -or $appProcess.HasExited -or
      $appProcess.MainWindowHandle -ne $WindowHandle -or $appProcess.MainWindowTitle -cne "Kaydence") {
    throw "Lost the Kaydence app window."
  }
  $root = [System.Windows.Automation.AutomationElement]::FromHandle($WindowHandle)
  if ($root.Current.ProcessId -ne $appProcess.Id) { throw "Unexpected app window owner." }
  $all = [System.Windows.Automation.Condition]::TrueCondition
  $scope = [System.Windows.Automation.TreeScope]::Descendants
  $trees = [System.Collections.Generic.List[object]]::new()
  $trees.Add($root.FindAll($scope, $all))
  $providers = @([NativeWindowProof]::ClassName($WindowHandle) + "=" + $trees[0].Count)
  foreach ($child in [NativeWindowProof]::WebViews($WindowHandle)) {
    if (-not [NativeWindowProof]::IsChild($WindowHandle, $child)) { continue }
    try {
      $web = [System.Windows.Automation.AutomationElement]::FromHandle($child)
      $items = $web.FindAll($scope, $all)
      if (-not [NativeWindowProof]::IsChild($WindowHandle, $child)) { continue }
      $providers += [NativeWindowProof]::ClassName($child) + "=" + $items.Count
      $trees.Add($items)
    } catch [System.Windows.Automation.ElementNotAvailableException] {
      # Navigation can replace a child while the main window stays open.
    }
  }
  $script:providerCounts = $providers
  # Ancestors can expose the same control. Runtime IDs are used only to
  # deduplicate this snapshot. A smaller subtree may be the only one with
  # the requested control.
  $seen = [System.Collections.Generic.HashSet[string]]::new()
  $snapshot = [System.Collections.Generic.List[object]]::new()
  foreach ($tree in $trees) {
    foreach ($item in $tree) {
      try {
        $runtimeId = $item.GetRuntimeId() -join "."
        if (-not $runtimeId -or $seen.Add($runtimeId)) { $snapshot.Add($item) }
      } catch [System.Windows.Automation.ElementNotAvailableException] {
        continue
      }
    }
  }
  return ,$snapshot
}

function Wait-UiaElement {
  param(
    [IntPtr] $WindowHandle,
    [string] $Name,
    [string] $ControlTypeName = "",
    [int] $Timeout = $TimeoutSeconds
  )

  $deadline = [DateTime]::UtcNow.AddSeconds($Timeout)
  while ([DateTime]::UtcNow -lt $deadline) {
    try {
      $elements = Get-ViewElements -WindowHandle $WindowHandle
      for ($index = 0; $index -lt $elements.Count; $index += 1) {
        $candidate = $elements[$index]
        if (([string] $candidate.Current.Name).Trim() -cne $Name) { continue }
        $programmaticName = $candidate.Current.ControlType.ProgrammaticName
        if ([string]::IsNullOrWhiteSpace($ControlTypeName) -or $programmaticName -eq "ControlType.$ControlTypeName") {
          return $candidate
        }
      }
    } catch [System.Windows.Automation.ElementNotAvailableException] {
      # WebView navigation can briefly replace the accessibility subtree.
    }
    Start-Sleep -Milliseconds 250
  }

  $typeDetail = if ([string]::IsNullOrWhiteSpace($ControlTypeName)) { "element" } else { $ControlTypeName }
  throw "Timed out waiting for UI Automation $typeDetail named '$Name'."
}

function Invoke-UiaButton {
  param(
    [IntPtr] $WindowHandle,
    [string] $Name
  )

  $button = Wait-UiaElement -WindowHandle $WindowHandle -Name $Name -ControlTypeName "Button"
  $pattern = $null
  if ($button.TryGetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern, [ref] $pattern)) {
    ([System.Windows.Automation.InvokePattern] $pattern).Invoke()
    return
  }

  $legacyPattern = $null
  if ($button.TryGetCurrentPattern([System.Windows.Automation.LegacyIAccessiblePattern]::Pattern, [ref] $legacyPattern)) {
    ([System.Windows.Automation.LegacyIAccessiblePattern] $legacyPattern).DoDefaultAction()
    return
  }

  throw "UI Automation button '$Name' exposes neither Invoke nor default-action support."
}

function Export-UiaTree {
  param(
    [IntPtr] $WindowHandle,
    [string] $Path
  )

  $elements = Get-ViewElements -WindowHandle $WindowHandle
  $lines = [System.Collections.Generic.List[string]]::new()
  $null = $lines.Add("index`tcontrol_type`tname`tautomation_id`tenabled")
  $limit = [Math]::Min($elements.Count, 2000)
  for ($index = 0; $index -lt $limit; $index += 1) {
    try {
      $element = $elements[$index]
      $name = ($element.Current.Name -replace "[`r`n`t]+", " ").Trim()
      $automationId = ($element.Current.AutomationId -replace "[`r`n`t]+", " ").Trim()
      $null = $lines.Add(
        "$index`t$($element.Current.ControlType.ProgrammaticName)`t$name`t$automationId`t$($element.Current.IsEnabled)"
      )
    } catch [System.Windows.Automation.ElementNotAvailableException] {
      $null = $lines.Add("$index`tElementNotAvailable")
    }
  }
  $lines | Set-Content -LiteralPath $Path -Encoding utf8
}

function Test-CapturedBitmap {
  param(
    [System.Drawing.Bitmap] $Bitmap,
    [int] $ExpectedWidth = 0,
    [int] $ExpectedHeight = 0
  )

  if ($ExpectedWidth -gt 0 -and $Bitmap.Width -ne $ExpectedWidth) {
    throw "Captured bitmap width is $($Bitmap.Width); expected $ExpectedWidth."
  }
  if ($ExpectedHeight -gt 0 -and $Bitmap.Height -ne $ExpectedHeight) {
    throw "Captured bitmap height is $($Bitmap.Height); expected $ExpectedHeight."
  }

  $colors = [System.Collections.Generic.HashSet[int]]::new()
  $minimumLuma = 255
  $maximumLuma = 0
  $sampleCount = 0
  $nonDarkCount = 0
  $stepX = [Math]::Max(1, [int] [Math]::Floor($Bitmap.Width / 75))
  $stepY = [Math]::Max(1, [int] [Math]::Floor($Bitmap.Height / 50))

  for ($y = 0; $y -lt $Bitmap.Height; $y += $stepY) {
    for ($x = 0; $x -lt $Bitmap.Width; $x += $stepX) {
      $color = $Bitmap.GetPixel($x, $y)
      $packed = ([int] $color.R -shl 16) -bor ([int] $color.G -shl 8) -bor [int] $color.B
      $null = $colors.Add($packed)
      $luma = [int] (($color.R * 299 + $color.G * 587 + $color.B * 114) / 1000)
      $minimumLuma = [Math]::Min($minimumLuma, $luma)
      $maximumLuma = [Math]::Max($maximumLuma, $luma)
      if ($luma -gt 8) { $nonDarkCount += 1 }
      $sampleCount += 1
    }
  }

  $nonDarkRatio = if ($sampleCount -gt 0) { $nonDarkCount / $sampleCount } else { 0 }
  if ($colors.Count -lt 24 -or ($maximumLuma - $minimumLuma) -lt 20 -or $nonDarkRatio -lt 0.10) {
    throw "Capture appears blank or uniform (colors=$($colors.Count), luma=${minimumLuma}-${maximumLuma}, non_dark=$([Math]::Round($nonDarkRatio, 3)))."
  }

  return [ordered]@{
    width = $Bitmap.Width
    height = $Bitmap.Height
    sampled_colors = $colors.Count
    minimum_luma = $minimumLuma
    maximum_luma = $maximumLuma
    non_dark_ratio = [Math]::Round($nonDarkRatio, 4)
  }
}

function Capture-Region {
  param(
    [IntPtr] $WindowHandle,
    [int] $X,
    [int] $Y,
    [int] $Width,
    [int] $Height,
    [string] $Path,
    [int] $ExpectedWidth = 0,
    [int] $ExpectedHeight = 0
  )

  $bitmap = [System.Drawing.Bitmap]::new(
    $Width,
    $Height,
    [System.Drawing.Imaging.PixelFormat]::Format24bppRgb
  )
  try {
    $graphics = [System.Drawing.Graphics]::FromImage($bitmap)
    try {
      if ([NativeWindowProof]::GetForegroundWindow() -ne $WindowHandle) {
        throw "The Kaydence test window is not in the foreground."
      }
      $graphics.CopyFromScreen(
        $X,
        $Y,
        0,
        0,
        [System.Drawing.Size]::new($Width, $Height),
        [System.Drawing.CopyPixelOperation]::SourceCopy
      )
      if ([NativeWindowProof]::GetForegroundWindow() -ne $WindowHandle) {
        throw "Foreground changed during the capture. Dropping the frame."
      }
    } finally {
      $graphics.Dispose()
    }
    $validation = Test-CapturedBitmap -Bitmap $bitmap -ExpectedWidth $ExpectedWidth -ExpectedHeight $ExpectedHeight
    $bitmap.Save($Path, [System.Drawing.Imaging.ImageFormat]::Png)
  } finally {
    $bitmap.Dispose()
  }

  $validation["file"] = [System.IO.Path]::GetFileName($Path)
  $validation["sha256"] = (Get-FileHash -Algorithm SHA256 -LiteralPath $Path).Hash.ToLowerInvariant()
  return $validation
}

function Capture-AppState {
  param(
    [IntPtr] $WindowHandle,
    [string] $Slug,
    [string] $ExpectedName
  )

  $null = Wait-UiaElement -WindowHandle $WindowHandle -Name $ExpectedName
  $null = [NativeWindowProof]::ShowWindowAsync($WindowHandle, 9)
  $null = [NativeWindowProof]::SetForegroundWindow($WindowHandle)
  Start-Sleep -Milliseconds 600

  $metrics = Get-WindowMetrics -WindowHandle $WindowHandle
  if ($metrics.ClientWidth -ne 900 -or $metrics.ClientHeight -ne 600) {
    throw "Client changed to $($metrics.ClientWidth)x$($metrics.ClientHeight) before '$Slug' capture."
  }

  $clientOrigin = [NativeWindowProof+POINT]::new()
  $clientOrigin.X = 0
  $clientOrigin.Y = 0
  if (-not [NativeWindowProof]::ClientToScreen($WindowHandle, [ref] $clientOrigin)) {
    throw "ClientToScreen failed with Win32 error $([Runtime.InteropServices.Marshal]::GetLastWin32Error())."
  }

  $clientPath = Join-Path $OutputDirectory "$Slug-native-windows.png"
  $windowPath = Join-Path $OutputDirectory "$Slug-native-windows-runner.png"
  $uiaPath = Join-Path $OutputDirectory "$Slug-native-windows-uia.tsv"
  $clientCapture = Capture-Region `
    -WindowHandle $WindowHandle `
    -X $clientOrigin.X `
    -Y $clientOrigin.Y `
    -Width $metrics.ClientWidth `
    -Height $metrics.ClientHeight `
    -Path $clientPath `
    -ExpectedWidth 900 `
    -ExpectedHeight 600
  $windowCapture = Capture-Region `
    -WindowHandle $WindowHandle `
    -X $metrics.WindowX `
    -Y $metrics.WindowY `
    -Width $metrics.WindowWidth `
    -Height $metrics.WindowHeight `
    -Path $windowPath
  Export-UiaTree -WindowHandle $WindowHandle -Path $uiaPath

  return [ordered]@{
    slug = $Slug
    expected_uia_name = $ExpectedName
    client = $clientCapture
    native_window = $windowCapture
    uia_tree = [System.IO.Path]::GetFileName($uiaPath)
    uia_tree_sha256 = (Get-FileHash -Algorithm SHA256 -LiteralPath $uiaPath).Hash.ToLowerInvariant()
  }
}

$appProcess = $null
$windowHandle = [IntPtr]::Zero
$script:providerCounts = @()
$captures = [System.Collections.Generic.List[object]]::new()
$failure = $null
$startedAt = [DateTime]::UtcNow

try {
  if (-not [System.Environment]::UserInteractive) {
    throw "The runner does not expose an interactive Windows session. Native WebView proof cannot be claimed."
  }
  if (-not (Test-Path -LiteralPath $ExecutablePath)) {
    throw "Release executable not found: $ExecutablePath"
  }

  try {
    $null = [NativeWindowProof]::SetProcessDpiAwarenessContext([IntPtr]::new(-4))
  } catch {
    Write-Host "DPI awareness context was already fixed by the runner host; continuing with measured client bounds."
  }

  # Test process only. No system or user policy overrides. Elevated hosts
  # may ignore this hint, so the UIA evidence below is always required.
  $previousArguments = $env:WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS
  try {
    $env:WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS = "--force-renderer-accessibility"
    $appProcess = Start-Process -FilePath $ExecutablePath -PassThru
  } finally {
    $env:WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS = $previousArguments
  }
  $windowHandle = Wait-NativeWindow -Process $appProcess -Timeout $TimeoutSeconds
  Write-Host "Found the Kaydence window ($([NativeWindowProof]::ClassName($windowHandle)))."
  $null = Resize-NativeClient -WindowHandle $windowHandle -Width 900 -Height 600
  $null = [NativeWindowProof]::ShowWindowAsync($windowHandle, 9)
  $null = [NativeWindowProof]::SetForegroundWindow($windowHandle)

  # Match controls unique to the active view, not labels also present
  # in the navigation rail. Use an empty profile on an isolated runner.
  $null = Wait-UiaElement -WindowHandle $windowHandle -Name "Offline speech model"
  $captures.Add((Capture-AppState -WindowHandle $windowHandle -Slug "01-dictate" -ExpectedName "Set up local dictation."))

  Invoke-UiaButton -WindowHandle $windowHandle -Name "Personal Lexicon"
  $captures.Add((Capture-AppState -WindowHandle $windowHandle -Slug "02-lexicon" -ExpectedName "Filter Personal Lexicon"))

  Invoke-UiaButton -WindowHandle $windowHandle -Name "System Doctor"
  $captures.Add((Capture-AppState -WindowHandle $windowHandle -Slug "03-doctor" -ExpectedName "Dictation checks"))
  foreach ($permissionName in @("Microphone", "Dictation shortcut", "Text delivery")) {
    $null = Wait-UiaElement -WindowHandle $windowHandle -Name $permissionName
  }

  Invoke-UiaButton -WindowHandle $windowHandle -Name "Conductor"
  $captures.Add((Capture-AppState -WindowHandle $windowHandle -Slug "04-conductor" -ExpectedName "Conductor Confirm Gate"))

  Invoke-UiaButton -WindowHandle $windowHandle -Name "History & Settings"
  $captures.Add((Capture-AppState -WindowHandle $windowHandle -Slug "05-history" -ExpectedName "Local dictation history"))

  $manifest = [ordered]@{
    schema_version = 1
    result = "pass"
    providers = $script:providerCounts
    captured_at_utc = [DateTime]::UtcNow.ToString("o")
    elapsed_seconds = [Math]::Round(([DateTime]::UtcNow - $startedAt).TotalSeconds, 3)
    commit = $env:GITHUB_SHA
    run_id = $env:GITHUB_RUN_ID
    run_attempt = $env:GITHUB_RUN_ATTEMPT
    workflow = $env:GITHUB_WORKFLOW
    executable = [System.IO.Path]::GetFileName($ExecutablePath)
    executable_sha256 = (Get-FileHash -Algorithm SHA256 -LiteralPath $ExecutablePath).Hash.ToLowerInvariant()
    host = (Get-HostFacts)
    source_hashes = (Get-SourceHashes)
    captures = $captures
    boundary = "This proves native Windows Tauri/WebView rendering and UI Automation navigation only. It does not prove microphone, global hotkey, text injection, secure-field refusal, ASR, or first-dictation readiness."
  }
  $manifest | ConvertTo-Json -Depth 10 | Set-Content -LiteralPath (Join-Path $OutputDirectory "manifest.json") -Encoding utf8
  Write-Host "Windows native WebView proof passed: $($captures.Count) states captured in $OutputDirectory"
} catch {
  $failure = [ordered]@{
    schema_version = 1
    result = "fail"
    providers = $script:providerCounts
    failed_at_utc = [DateTime]::UtcNow.ToString("o")
    elapsed_seconds = [Math]::Round(([DateTime]::UtcNow - $startedAt).TotalSeconds, 3)
    commit = $env:GITHUB_SHA
    run_id = $env:GITHUB_RUN_ID
    executable = $ExecutablePath
    host = (Get-HostFacts)
    source_hashes = (Get-SourceHashes)
    completed_captures = $captures
    error = $_.Exception.Message
    script_stack = $_.ScriptStackTrace
    boundary = "Failure is fail-closed. No Windows WebView proof may be claimed from this run."
  }
  # Preserve a diagnostic on the clean hosted runner only. A failed lookup
  # is never a successful capture and must not include another app's tree.
  if ($env:GITHUB_ACTIONS -eq "true" -and $env:RUNNER_ENVIRONMENT -eq "github-hosted" -and
      $windowHandle -ne [IntPtr]::Zero -and $null -ne $appProcess -and -not $appProcess.HasExited) {
    try {
      $owner = [System.Windows.Automation.AutomationElement]::FromHandle($windowHandle)
      if ($owner.Current.ProcessId -eq $appProcess.Id) {
        Export-UiaTree -WindowHandle $windowHandle -Path (Join-Path $OutputDirectory "failure-uia.tsv")
      }
    } catch {
      Write-Host "WebView tree unavailable after the failed assertion."
    }
  }
  $failure | ConvertTo-Json -Depth 10 | Set-Content -LiteralPath (Join-Path $OutputDirectory "failure.json") -Encoding utf8
} finally {
  if ($null -ne $appProcess -and -not $appProcess.HasExited) {
    Stop-Process -Id $appProcess.Id -Force -ErrorAction SilentlyContinue
    $appProcess.WaitForExit(5000) | Out-Null
  }
}

if ($null -ne $failure) {
  Write-Host "::error::$($failure.error)"
  exit 1
}
