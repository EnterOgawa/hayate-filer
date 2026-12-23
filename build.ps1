# 実行ファイルと、書庫処理に必要な DLL・対応ソース・ライセンスを output に配置する。
param([switch]$Release)

$ErrorActionPreference = 'Stop'
Push-Location -LiteralPath $PSScriptRoot
try {
	# 公式の 7z2606-x64.exe から抽出した 7z.dll と同じ版のソースを配布する。
	# https://github.com/ip7z/7zip/releases/tag/26.06
	# ビルド時のみ検証し、利用者による互換 DLL への差し替えは制限しない。
	$sevenZipDir = Join-Path $PSScriptRoot 'third_party\7zip'
	$sevenZipSource = '7z2606-src.tar.xz'
	$sevenZipHashes = @{
		'7z.dll' = '500DB9EB17F3C21B729BA41DD02ECFE1823DA05028C7E4BA129084CC74CC364E'
		$sevenZipSource = 'A4E374C8F864F51DF48C2CFD0E1413EC3B2EA030DEAE852D6A655402EBB61AC4'
	}
	foreach ($name in $sevenZipHashes.Keys) {
		$hash = Get-FileHash -LiteralPath (Join-Path $sevenZipDir $name) -Algorithm SHA256
		if ($hash.Hash -ne $sevenZipHashes[$name]) { throw "7-Zip の SHA-256 が一致しません ($name)。" }
	}

	$options = @('build', '--workspace', '--bins', '--locked', '--message-format=json-render-diagnostics')
	if ($Release) { $options += '--release' }

	$executables = @(cargo @options | ForEach-Object {
		$message = $_ | ConvertFrom-Json
		if ($message.reason -eq 'compiler-artifact' -and
			$message.target.kind -contains 'bin' -and
			$message.executable -like '*.exe') {
			$message
		}
	})
	if ($LASTEXITCODE -ne 0) { throw 'Cargo build failed.' }
	if (!$executables.Count) { throw 'No Windows executable was built.' }
	foreach ($artifact in $executables) {
		$reader = [System.Reflection.PortableExecutable.PEReader]::new([System.IO.File]::OpenRead($artifact.executable))
		try {
			if ($reader.PEHeaders.CoffHeader.Machine -ne 'Amd64') {
				throw '同梱の 7z.dll に合わせて Windows x64 をビルド対象にしてください。'
			}
		} finally {
			$reader.Dispose()
		}
	}

	$outputDir = Join-Path $PSScriptRoot 'output'
	$sevenZipDocs = Join-Path $outputDir 'third_party\7zip'
	[System.IO.Directory]::CreateDirectory($sevenZipDocs) | Out-Null
	foreach ($name in 'License.txt', 'LGPL-2.1.txt', $sevenZipSource) {
		Copy-Item -LiteralPath (Join-Path $sevenZipDir $name) -Destination $sevenZipDocs -Force
	}
	Copy-Item -LiteralPath (Join-Path $PSScriptRoot 'LICENSE') -Destination $outputDir -Force
	Copy-Item -LiteralPath (Join-Path $PSScriptRoot 'THIRD-PARTY-NOTICES.txt') -Destination $outputDir -Force
	Copy-Item -LiteralPath (Join-Path $sevenZipDir '7z.dll') -Destination $outputDir -Force
	foreach ($artifact in $executables) {
		$source = $artifact.executable
		$destination = Join-Path $outputDir ([System.IO.Path]::GetFileName($source))
		Copy-Item -LiteralPath $source -Destination $destination -Force
		Write-Output $destination
	}
} finally {
	Pop-Location
}
