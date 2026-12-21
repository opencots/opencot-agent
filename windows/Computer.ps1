# SPDX-License-Identifier: MIT
# Windows PowerShell 5.1. No machine-wide trust store or service registration.
param([Parameter(Mandatory=$true)][string]$Directory,[Parameter(Mandatory=$true)][string]$Archive)
$ErrorActionPreference='Stop'
$folder=Get-Item -LiteralPath $Directory
if (($folder.Attributes -band [IO.FileAttributes]::ReparsePoint) -or $folder.GetFileSystemInfos().Length) { throw 'Expected a fresh private directory' }
$acl=New-Object Security.AccessControl.DirectorySecurity
$owner=[Security.Principal.WindowsIdentity]::GetCurrent().User
$acl.SetAccessRuleProtection($true,$false)
$acl.AddAccessRule([Security.AccessControl.FileSystemAccessRule]::new($owner,'FullControl','ContainerInherit,ObjectInherit','None','Allow'))
Set-Acl -LiteralPath $Directory -AclObject $acl
Add-Type -AssemblyName System.IO.Compression.FileSystem
$stream=[IO.File]::OpenRead($Archive)
try {
    $sha=[Security.Cryptography.SHA256]::Create()
    $digest=[BitConverter]::ToString($sha.ComputeHash($stream)).Replace('-','').ToLowerInvariant()
    if($digest -ne 'a28ea8b74302e3c8bb3e8ecfc5b8b4ce4b81b47ebcf7926bd1fc136e9c2e03ac'){throw 'Unverified archive'}
    $stream.Position=0
    $zip=[IO.Compression.ZipArchive]::new($stream,[IO.Compression.ZipArchiveMode]::Read)
    $base=$folder.FullName+'\'
    foreach($entry in $zip.Entries){
        $path=[IO.Path]::GetFullPath([IO.Path]::Combine($base,$entry.FullName))
        if(!$path.StartsWith($base,[StringComparison]::OrdinalIgnoreCase) -or $entry.FullName.Contains(':')){throw 'Invalid package path'}
        if(!$entry.Name){continue}
        [IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($path))|Out-Null
        [IO.Compression.ZipFileExtensions]::ExtractToFile($entry,$path,$false)
    }
    $zip.Dispose()
}finally{$stream.Dispose()}
$files=@(Get-ChildItem -LiteralPath $Directory -Recurse -Filter 'computer_controller.exe' -File)
if($files.Count -ne 1){throw 'Computer executable missing'}
$rsa=[Security.Cryptography.RSACng]::new(2048)
try {
    $request=[Security.Cryptography.X509Certificates.CertificateRequest]::new('CN=localhost',$rsa,[Security.Cryptography.HashAlgorithmName]::SHA256,[Security.Cryptography.RSASignaturePadding]::Pkcs1)
    $san=[Security.Cryptography.X509Certificates.SubjectAlternativeNameBuilder]::new()
    $san.AddIpAddress([Net.IPAddress]::Loopback)
    $san.AddDnsName('localhost')
    $request.CertificateExtensions.Add($san.Build())
    $cert=$request.CreateSelfSigned([DateTimeOffset]::UtcNow.AddMinutes(-5),[DateTimeOffset]::UtcNow.AddDays(7))
    $parts=$rsa.ExportParameters($true)
    $jwk=@{ kty='RSA' }
    foreach($pair in @{n='Modulus';e='Exponent';d='D';p='P';q='Q';dp='DP';dq='DQ';qi='InverseQ'}.GetEnumerator()){
        $jwk[$pair.Key]=[Convert]::ToBase64String($parts.($pair.Value)).TrimEnd('=').Replace('+','-').Replace('/','_')
    }
    [Console]::OutputEncoding=[Text.UTF8Encoding]::new($false)
    [Console]::Write((@{exe=$files[0].FullName;cert=[Convert]::ToBase64String($cert.RawData);key=$jwk}|ConvertTo-Json -Compress))
}finally{$rsa.Dispose()}
