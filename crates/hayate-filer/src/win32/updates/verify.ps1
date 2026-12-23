# 検証中から起動まで対象を読み取り共有に限定する。親の終了後にも同じ検証を繰り返す。
$ErrorActionPreference = 'Stop'
$path = $env:HAYATE_DOWNLOAD
$launch = $env:HAYATE_LAUNCH -ceq '1'
try {
	$file = [IO.File]::Open($path, 'Open', 'Read', 'Read')
	try {
		if ((Get-FileHash -InputStream $file -Algorithm SHA256).Hash -ne $env:HAYATE_DIGEST) { throw 'digest' }
		$signature = Get-AuthenticodeSignature -LiteralPath $path
		if ($signature.Status -ne 'Valid') { throw 'signature' }
		# 配布用証明書の DER 全体を SHA-256 で照合する。
		$hash = [Security.Cryptography.SHA256]::Create()
		try {
			$pin = [BitConverter]::ToString($hash.ComputeHash($signature.SignerCertificate.RawData)).Replace('-', '')
			if ($pin -cne '6FB281BFEF63E3844B6DD21E99C85E7EBA049EC04A1B9FC1DEB6CA613D38DCAE') { throw 'publisher' }
		} finally {
			$hash.Dispose()
		}
		$info = [Diagnostics.FileVersionInfo]::GetVersionInfo($path)
		if ($info.ProductName.Trim() -cne 'HayateFiler' -or $info.FileDescription.Trim() -cne 'HayateFiler Setup' -or
			$info.ProductVersion.Trim() -cne $env:HAYATE_VERSION) { throw 'version' }
		if ($launch) {
			$parent = Get-Process -Id ([int]$env:HAYATE_PARENT) -ErrorAction SilentlyContinue
			if ($parent -and !$parent.WaitForExit(30000)) { throw 'busy' }
			$start = [Diagnostics.ProcessStartInfo]::new($path)
			$start.UseShellExecute = $false
			$installer = [Diagnostics.Process]::Start($start)
			$installer.WaitForExit()
		}
	} finally {
		$file.Dispose()
	}
} catch {
	exit 1
} finally {
	if ($launch) {
		[IO.File]::Delete($path)
		[IO.Directory]::Delete([IO.Path]::GetDirectoryName($path))
	}
}
