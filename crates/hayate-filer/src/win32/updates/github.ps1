# Windows PowerShell 5.1 で GitHub Releases を照会し、指定時だけインストーラーを新規保存する。
# 標準出力には照会結果の ASCII 1 行だけを返す。認証情報や応答本文をエラーに含めない。
$ErrorActionPreference = 'Stop'
$clock = [Diagnostics.Stopwatch]::StartNew()
$download = $null -ne $env:HAYATE_DOWNLOAD
$timeout = if ($download) { 120000 } else { 30000 }
$maximumSize = 128MB
$number = '(?:0|[1-9][0-9]{0,9})'
$versionPattern = $number + '\.' + $number + '\.' + $number + '\z'

function Get-RemainingTime {
	$remaining = $timeout - $clock.ElapsedMilliseconds
	if ($remaining -le 0) { throw 'timeout' }
	return [int]$remaining
}

# PowerShell の文字列変換を通さず、API 応答とバイナリに同じ時間・容量制限を適用する。
function Copy-Response([IO.Stream]$Source, [IO.Stream]$Destination, [long]$Limit) {
	$buffer = [byte[]]::new(65536)
	while ($true) {
		$read = $Source.ReadAsync($buffer, 0, $buffer.Length)
		if (!$read.Wait((Get-RemainingTime))) { throw 'timeout' }
		if ($read.Result -eq 0) { break }
		if ($Destination.Length + $read.Result -gt $Limit) { throw 'size' }
		$Destination.Write($buffer, 0, $read.Result)
	}
	if ($Destination.Length -eq 0) { throw 'empty' }
}

# 公開版には認証情報を渡さず、配布ファイルの転送先だけ HTTPS で 1 回許可する。
function Receive-PublicRelease([uri]$Url, [IO.Stream]$Destination, [long]$Limit) {
	[Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
	for ($hop = 0; $hop -le 1; $hop++) {
		$request = [Net.HttpWebRequest]::Create($Url)
		$request.UserAgent = 'HayateFiler'
		$request.AllowAutoRedirect = $false
		$request.Timeout = Get-RemainingTime
		$response = $request.GetResponse()
		try {
			if ($response.StatusCode -eq 200) {
				Copy-Response $response.GetResponseStream() $Destination $Limit
				return
			}
			$Url = [uri]$response.Headers['Location']
			if (!$download -or $response.StatusCode -ne 302 -or $Url.Scheme -ne 'https' -or
				$Url.Host -ne 'release-assets.githubusercontent.com' -or !$Url.IsDefaultPort) { throw 'redirect' }
		} finally {
			$response.Dispose()
		}
	}
	throw 'redirect'
}

# 1 ページずつ取得し、公開順に依存せず 3 要素の版番号を数値で比較する。
function Find-Release {
	$latest = $null
	$result = 'none'
	$page = 1
	do {
		$query = '?per_page=100&page=' + $page
		$body = [IO.MemoryStream]::new()
		try {
			Receive-PublicRelease ('https://api.github.com/repos/EnterOgawa/hayate-filer/releases' + $query) $body 8MB
			$json = [Text.Encoding]::UTF8.GetString($body.ToArray())
			if (!$json.TrimStart().StartsWith('[')) { throw 'json' }
			$releases = ConvertFrom-Json -InputObject $json
		} finally {
			$body.Dispose()
		}
		foreach ($release in $releases) {
			if ($release.draft -ne $false -or ($release.prerelease -ne $false)) { continue }
			if ($release.tag_name -cnotmatch ('\Av' + $versionPattern)) { continue }
			$version = $release.tag_name.Substring(1)
			$parsed = $null
			if (![version]::TryParse($version, [ref]$parsed) -or $parsed -le $latest) { continue }
			$name = 'HayateFiler-' + $version + '-windows-x64-setup.exe'
			foreach ($asset in $release.assets) {
				if (!$name.Equals($asset.name, [StringComparison]::Ordinal) -or $asset.state -cne 'uploaded' -or
					$asset.size -le 0 -or $asset.size -gt $maximumSize -or
					$asset.id -cnotmatch '\A[1-9][0-9]{0,18}\z' -or
					$asset.digest -cnotmatch '\Asha256:([a-fA-F0-9]{64})\z') { continue }
				$latest = $parsed
				$result = $version + ' ' + $asset.id + ' ' + $Matches[1]
				break
			}
		}
		$page++
	} while ($releases.Count -eq 100)
	return $result
}

try {
	if ($env:HAYATE_CHANNEL -cne 'public') { throw 'channel' }
	if (!$download) {
		[Console]::WriteLine((Find-Release))
	} else {
		$version = $env:HAYATE_VERSION
		$parsed = $null
		$path = $env:HAYATE_DOWNLOAD
		if ($version -cnotmatch ('\A' + $versionPattern) -or ![version]::TryParse($version, [ref]$parsed) -or
			$env:HAYATE_ASSET_ID -cnotmatch '\A[1-9][0-9]{0,18}\z' -or
			$path -notmatch '\A[A-Za-z]:\\[^:]+\z' -or [IO.Path]::GetFullPath($path) -cne $path) { throw 'input' }
		# 既存ファイルは開かない。失敗時の一時ファイルは呼び出し側が作業ディレクトリと共に破棄する。
		$file = [IO.File]::Open($path, [IO.FileMode]::CreateNew, [IO.FileAccess]::Write, [IO.FileShare]::None)
		try {
			$url = 'https://github.com/EnterOgawa/hayate-filer/releases/download/v' + $version +
				'/HayateFiler-' + $version + '-windows-x64-setup.exe'
			Receive-PublicRelease $url $file $maximumSize
		} finally {
			$file.Dispose()
		}
	}
} catch {
	exit 1
}
