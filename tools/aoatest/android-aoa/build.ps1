# 无 Gradle 手动出包：aapt2 -> javac -> d8 -> zipalign -> apksigner
$ErrorActionPreference = 'Stop'
$proj = $PSScriptRoot
$sdk  = if ($env:ANDROID_HOME) { $env:ANDROID_HOME } else { Join-Path $env:LOCALAPPDATA 'Android\Sdk' }
$bt   = Join-Path $sdk 'build-tools\35.0.0'
$jar  = Join-Path $sdk 'platforms\android-35\android.jar'
$b    = Join-Path $proj 'build'
Remove-Item -Recurse -Force $b -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Force -Path "$b\classes","$b\dex" | Out-Null

& "$bt\aapt2.exe" compile --dir (Join-Path $proj 'res') -o "$b\res.zip"
if ($LASTEXITCODE) { throw "aapt2 compile failed" }
& "$bt\aapt2.exe" link -o "$b\base.apk" -I $jar --manifest (Join-Path $proj 'AndroidManifest.xml') "$b\res.zip"
if ($LASTEXITCODE) { throw "aapt2 link failed" }
& javac -encoding UTF-8 --release 17 -classpath $jar -d "$b\classes" (Join-Path $proj 'java\com\udp2cal\aoatest\AoaEchoActivity.java')
if ($LASTEXITCODE) { throw "javac failed" }
& "$bt\d8.bat" --lib $jar --min-api 29 --output "$b\dex" (Get-ChildItem -Recurse "$b\classes" -Filter *.class | Select-Object -ExpandProperty FullName)
if ($LASTEXITCODE) { throw "d8 failed" }
Copy-Item "$b\base.apk" "$b\app.apk" -Force
Add-Type -AssemblyName System.IO.Compression.FileSystem
$zip = [IO.Compression.ZipFile]::Open("$b\app.apk", 'Update')
[IO.Compression.ZipFileExtensions]::CreateEntryFromFile($zip, "$b\dex\classes.dex", 'classes.dex', 'Optimal') | Out-Null
$zip.Dispose()
& "$bt\zipalign.exe" -f 4 "$b\app.apk" "$b\app-aligned.apk"
if ($LASTEXITCODE) { throw "zipalign failed" }
$ks = Join-Path $env:USERPROFILE '.android\debug.keystore'
& "$bt\apksigner.bat" sign --ks $ks --ks-pass pass:android --key-pass pass:android --ks-key-alias androiddebugkey --out "$b\aoa-echo.apk" "$b\app-aligned.apk"
if ($LASTEXITCODE) { throw "apksigner failed" }
& "$bt\apksigner.bat" verify --print-certs "$b\aoa-echo.apk" | Select-Object -First 3
Get-Item "$b\aoa-echo.apk" | Select-Object FullName, Length
