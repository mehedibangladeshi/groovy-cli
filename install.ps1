# Installs the latest Windows release binary for the current user. No administrator rights
# are needed for the binary. Works in Windows PowerShell 5.1 and PowerShell 7.
$Repo = 'mehedibangladeshi/groovy-cli'
$Name = 'groovy-cli'

# Overrides (environment variables):
#   INSTALL_BASE_URL  directory holding the archives and SHA256SUMS
#                     (https://, file://, or http:// on localhost only)
#   INSTALL_BIN_DIR   where to put the binary (default: %LOCALAPPDATA%\Programs\<name>)

# Everything runs from this function, called on the last line, so that a truncated
# download runs nothing. It throws instead of calling exit, which would close the shell.
function Install-Release {
    $ErrorActionPreference = 'Stop'
    $ProgressPreference = 'SilentlyContinue'

    $base = $env:INSTALL_BASE_URL
    if (-not $base) { $base = "https://github.com/$Repo/releases/latest/download" }
    $base = $base.TrimEnd('/')
    if ($base -notmatch '^(https://|file://|http://(localhost|127\.0\.0\.1)(:\d*)?(/|$))') {
        throw "Refusing download URL (https required): $base"
    }

    $binDir = $env:INSTALL_BIN_DIR
    $legacyDir = $binDir
    if (-not $binDir) {
        if (-not $env:LOCALAPPDATA) { throw 'LOCALAPPDATA is not set; set INSTALL_BIN_DIR' }
        $binDir = Join-Path $env:LOCALAPPDATA "Programs\$Name"
        $legacyDir = Join-Path $env:LOCALAPPDATA 'Programs\groovy-play'
    }

    $arch = $env:PROCESSOR_ARCHITEW6432
    if (-not $arch) { $arch = $env:PROCESSOR_ARCHITECTURE }
    if ($arch -eq 'ARM64') {
        Write-Host 'No native ARM64 build; installing the x64 build (needs Windows 11 x64 emulation).'
    } elseif ($arch -ne 'AMD64') {
        throw "Unsupported CPU: $arch"
    }
    $asset = "$Name-x86_64-pc-windows-msvc.zip"

    [Net.ServicePointManager]::SecurityProtocol =
        [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12

    $tmp = Join-Path ([IO.Path]::GetTempPath()) ("$Name-install-" + [Guid]::NewGuid().ToString('N'))
    New-Item -ItemType Directory -Path $tmp | Out-Null
    try {
        $archive = Join-Path $tmp $asset
        $sums = Join-Path $tmp 'SHA256SUMS'
        Write-Host "Downloading $asset from $base"
        Save-Url "$base/$asset" $archive
        Save-Url "$base/SHA256SUMS" $sums

        $expected = @(Get-Content -LiteralPath $sums | ForEach-Object {
            $fields = $_.Trim() -split '\s+'
            if ($fields.Count -eq 2 -and $fields[1].TrimStart('*') -ceq $asset) { $fields[0] }
        })
        if ($expected.Count -ne 1) {
            throw "SHA256SUMS has no single entry for $asset; nothing installed"
        }
        $actual = (Get-FileHash -LiteralPath $archive -Algorithm SHA256).Hash
        if ($actual -ne $expected[0]) { throw "Checksum mismatch for $asset; nothing installed" }
        Write-Host 'Checksum OK'

        $unpacked = Join-Path $tmp 'unpacked'
        Expand-Archive -LiteralPath $archive -DestinationPath $unpacked
        $exe = Join-Path $unpacked "$Name.exe"
        if (-not (Test-Path -LiteralPath $exe -PathType Leaf)) { throw "Archive does not contain $Name.exe" }

        New-Item -ItemType Directory -Path $binDir -Force | Out-Null
        $destination = Join-Path $binDir "$Name.exe"
        try {
            Copy-Item -LiteralPath $exe -Destination $destination -Force
        } catch {
            throw "Cannot write $destination (close $Name if it is running): $_"
        }
        Write-Host "Installed $destination"
        try {
            $dir = Get-Item -LiteralPath $legacyDir -Force -ErrorAction SilentlyContinue
            if ($dir -and $dir.PSIsContainer -and -not ($dir.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
                $legacy = Join-Path $legacyDir 'groovy-play.exe'
                $item = Get-Item -LiteralPath $legacy -Force -ErrorAction SilentlyContinue
                if ($item -and -not $item.PSIsContainer -and -not ($item.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
                    Remove-Item -LiteralPath $legacy -ErrorAction Stop
                    Write-Host "Removed old binary $legacy"
                }
            }
        } catch {
            Write-Host "Could not remove the old binary from $legacyDir; the new binary is installed."
        }
    } finally {
        Remove-Item -LiteralPath $tmp -Recurse -Force -ErrorAction SilentlyContinue
    }

    Write-Host 'PATH was not changed. If it still lists the old install folder, remove that entry yourself.'
    $onPath = @($env:Path -split ';' | ForEach-Object { $_.TrimEnd('\') }) -contains $binDir.TrimEnd('\')
    if (-not $onPath) {
        Write-Host ''
        Write-Host "$binDir is not on your PATH. To add it for your user, then open a new terminal:"
        Write-Host "  [Environment]::SetEnvironmentVariable('Path', [Environment]::GetEnvironmentVariable('Path','User') + ';$($binDir.Replace("'", "''"))', 'User')"
    }

    Test-Dependencies
}

# Downloads one file. Redirects are followed by hand so that every hop can be checked:
# https never redirects to anything but https.
function Save-Url([string]$Url, [string]$Path) {
    $uri = New-Object Uri($Url)
    if ($uri.IsFile) {
        Copy-Item -LiteralPath $uri.LocalPath -Destination $Path
        return
    }
    for ($hop = 0; $hop -le 10; $hop++) {
        $request = [Net.WebRequest]::Create($uri)
        $request.AllowAutoRedirect = $false
        $request.UserAgent = "$Name-installer"
        try {
            $response = $request.GetResponse()
        } catch {
            # PowerShell 7 reports a redirect as an error that carries the response.
            $failure = $_.Exception
            while ($failure -and -not ($failure -is [Net.WebException])) { $failure = $failure.InnerException }
            if (-not $failure -or -not $failure.Response) { throw }
            $response = $failure.Response
        }
        try {
            $status = [int]$response.StatusCode
            if ($status -eq 200) {
                $file = [IO.File]::Create($Path)
                try { $response.GetResponseStream().CopyTo($file) } finally { $file.Dispose() }
                return
            }
            $location = $response.Headers['Location']
            if ($status -lt 300 -or $status -gt 399 -or -not $location) {
                throw "Download failed (HTTP $status): $uri"
            }
            $next = New-Object Uri($uri, $location)
            $local = $uri.Scheme -eq 'http' -and $next.Scheme -eq 'http' -and
                @('localhost', '127.0.0.1') -contains $next.Host -and -not $next.UserInfo
            if ($next.Scheme -ne 'https' -and -not $local) { throw "Refusing redirect to $next" }
            $uri = $next
        } finally {
            $response.Close()
        }
    }
    throw "Too many redirects: $Url"
}

function Test-Dependencies {
    $missing = @('mpv', 'yt-dlp' | Where-Object { -not (Get-Command $_ -CommandType Application -ErrorAction SilentlyContinue) })
    $hasScoop = [bool](Get-Command scoop -ErrorAction SilentlyContinue)
    $hasWinget = [bool](Get-Command winget -ErrorAction SilentlyContinue)

    if ($missing.Count -gt 0) {
        Write-Host ''
        Write-Host "Missing programs needed for playback: $($missing -join ' ')"

        # Each entry is one command: the program followed by its arguments.
        $commands = @()
        if ($hasScoop) {
            # mpv is in the "extras" bucket; adding a bucket needs git.
            if ($missing -contains 'mpv') { $commands += , @('scoop', 'bucket', 'add', 'extras') }
            $commands += , (@('scoop', 'install') + $missing)
        } elseif ($hasWinget) {
            if ($missing -contains 'mpv') {
                # Never run for the user: the winget package downloads from a third party.
                Write-Host 'Install mpv yourself: https://mpv.io/installation/'
                Write-Host '  or: winget install --exact --id shinchiro.mpv (third-party download; may not add mpv to PATH)'
            }
            if ($missing -contains 'yt-dlp') {
                $commands += , @('winget', 'install', '--exact', '--id', 'yt-dlp.yt-dlp')
            }
        }

        if ($commands.Count -eq 0 -and -not $hasWinget) {
            Write-Host 'Install them with scoop or winget, or from their project pages, and keep them on PATH.'
        } elseif ($commands.Count -gt 0) {
            Write-Host 'To install:'
            foreach ($command in $commands) { Write-Host "  $($command -join ' ')" }

            if ([Environment]::UserInteractive -and -not [Console]::IsInputRedirected) {
                $answer = ''
                try { $answer = Read-Host 'Run that now? [y/N]' } catch { $answer = '' }
                if ($answer -match '^(y|yes)$') {
                    # A tool writing to stderr must not abort the script.
                    $ErrorActionPreference = 'Continue'
                    foreach ($command in $commands) {
                        $program = $command[0]
                        $arguments = $command[1..($command.Count - 1)]
                        $global:LASTEXITCODE = 0
                        try {
                            & $program @arguments
                            if (-not $? -or $LASTEXITCODE -ne 0) {
                                Write-Host "Failed (exit code $LASTEXITCODE): $($command -join ' ')"
                            }
                        } catch {
                            Write-Host "Failed: $_"
                        }
                    }
                    $ErrorActionPreference = 'Stop'
                    Write-Host 'Open a new terminal and check that mpv and yt-dlp run.'
                } else {
                    Write-Host 'Skipped.'
                }
            }
        }
    }

    if (-not (Get-Command deno -ErrorAction SilentlyContinue)) {
        Write-Host ''
        Write-Host 'Note: for some sites yt-dlp also needs a JavaScript runtime such as deno.'
        if ($hasScoop) { Write-Host '  scoop install deno' }
        elseif ($hasWinget) { Write-Host '  winget install --exact --id DenoLand.Deno' }
    }
}

Install-Release
