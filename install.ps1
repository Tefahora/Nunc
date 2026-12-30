# Installs Nunc, or brings its newest version, for the current user only:
#   irm https://github.com/Tefahora/Nunc/releases/latest/download/install.ps1 | iex
# It writes in $HOME\.nunc\bin, and adds that folder to the path of the user. Nothing asks for the rights of an administrator.
# In ASCII, for Windows PowerShell 5.1. All is in one block: a script that is cut on its way does nothing.
& {
    $ErrorActionPreference = 'Stop'
    $ProgressPreference = 'SilentlyContinue'
    $from = 'https://github.com/Tefahora/Nunc/releases/latest/download'
    $name = 'nunc-windows-x64.zip'
    $bin = Join-Path $HOME '.nunc\bin'
    $settings = 'HKCU:\Environment'

    if (-not [Environment]::Is64BitOperatingSystem) { throw 'Nunc needs a 64-bit Windows.' }

    $work = Join-Path ([IO.Path]::GetTempPath()) "nunc-install-$([Guid]::NewGuid())"
    New-Item -ItemType Directory $work | Out-Null
    try {
        Write-Host 'Downloading Nunc...'
        $zip = Join-Path $work $name
        Invoke-WebRequest "$from/$name" -OutFile $zip -UseBasicParsing
        Invoke-WebRequest "$from/$name.sha256" -OutFile "$zip.sha256" -UseBasicParsing
        $wanted = ((Get-Content "$zip.sha256" -Raw).Trim() -split '\s+')[0]
        $found = (Get-FileHash $zip -Algorithm SHA256).Hash
        if ($found -ne $wanted) { throw 'The download is damaged: nothing was installed. Try again.' }

        $new = Join-Path $work 'new'
        Expand-Archive $zip $new
        $version = & (Join-Path $new 'nunc.exe') --version
        if ($LASTEXITCODE -ne 0) { throw 'The program does not start on this computer: nothing was installed.' }

        New-Item -ItemType Directory -Force $bin | Out-Null
        # Those of the updates before, once nothing runs them any more.
        Get-ChildItem $bin -Filter 'nunc.exe.old-*' | Remove-Item -Force -ErrorAction SilentlyContinue
        $exe = Join-Path $bin 'nunc.exe'
        $old = "$exe.old-$([Guid]::NewGuid().ToString('N'))"
        # Windows lets a program that runs be renamed, not replaced.
        if (Test-Path $exe) { Move-Item $exe $old }
        try {
            Copy-Item (Join-Path $new '*') $bin -Force
        } catch {
            if (Test-Path $old) { Move-Item $old $exe -Force }
            throw
        }
        Remove-Item $old -Force -ErrorAction SilentlyContinue
    } finally {
        Remove-Item $work -Recurse -Force -ErrorAction SilentlyContinue
    }

    # Read as it is written, or the variables in it, such as %USERPROFILE%, would be lost.
    $key = Get-Item $settings
    $path = [string]$key.GetValue('Path', '', 'DoNotExpandEnvironmentNames')
    $there = $path -split ';' | ForEach-Object { [Environment]::ExpandEnvironmentVariables($_).TrimEnd('\') }
    if ($there -notcontains $bin) {
        $all = (@($path.TrimEnd(';'), $bin) | Where-Object { $_ }) -join ';'
        Set-ItemProperty $settings Path $all -Type ExpandString
        # A variable changed this way, even one that is not there, tells Windows to read them again.
        [Environment]::SetEnvironmentVariable('NUNC_INSTALL', $null, 'User')
    }
    if (($env:Path -split ';') -notcontains $bin) { $env:Path = "$($env:Path.TrimEnd(';'));$bin" }

    Write-Host "$version is installed in $bin"
    if (-not (Get-Command git -ErrorAction SilentlyContinue)) { Write-Host 'Nunc also needs Git: https://git-scm.com' }
    Write-Host 'In the folder of a project, type: nunc'
}
