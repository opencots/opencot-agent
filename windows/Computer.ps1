# SPDX-License-Identifier: MIT
# Windows PowerShell 5.1. No machine-wide trust store or service registration.
param([Parameter(Mandatory=$true)][string]$Directory,[string]$Archive,[switch]$Serve)
$ErrorActionPreference='Stop'
$folder=Get-Item -LiteralPath $Directory
if ($Serve) {
    # The frozen controller has a launcher, server and worker children. Join
    # the job before starting any of them. The only job handle lives here.
    Add-Type -TypeDefinition @"
using System;
using System.Diagnostics;
using System.Runtime.InteropServices;
using System.Threading.Tasks;
public static class DesktopControllerJob {
    [DllImport("kernel32.dll", CharSet=CharSet.Unicode)] static extern IntPtr CreateJobObject(IntPtr attr, string name);
    [DllImport("kernel32.dll")] static extern bool SetInformationJobObject(IntPtr job, int kind, IntPtr data, uint length);
    [DllImport("kernel32.dll")] static extern bool AssignProcessToJobObject(IntPtr job, IntPtr process);
    public static void Run(string exe, string cwd) {
        // JOBOBJECT_EXTENDED_LIMIT_INFORMATION for the x64 Windows host.
        if (IntPtr.Size != 8) throw new PlatformNotSupportedException();
        IntPtr job = CreateJobObject(IntPtr.Zero, null);
        if (job == IntPtr.Zero) throw new InvalidOperationException();
        var info = new byte[144];
        BitConverter.GetBytes(0x2000).CopyTo(info,16); // JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
        var data = Marshal.AllocHGlobal(info.Length);
        try {
            Marshal.Copy(info,0,data,info.Length);
            if (!SetInformationJobObject(job,9,data,(uint)info.Length) ||
                !AssignProcessToJobObject(job,Process.GetCurrentProcess().Handle))
                throw new InvalidOperationException("Cannot contain controller processes");
        } finally { Marshal.FreeHGlobal(data); }
        var start = new ProcessStartInfo(exe) {
            WorkingDirectory=cwd, UseShellExecute=false, CreateNoWindow=true, RedirectStandardInput=true
        };
        using (var child=Process.Start(start)) {
            child.StandardInput.Close();
            var parent=Task.Run(() => Console.ReadLine());
            while (!child.WaitForExit(300) && !parent.IsCompleted) {}
        }
    }
}
"@
    [DesktopControllerJob]::Run((Join-Path $folder.FullName 'computer_controller.exe'),$folder.FullName)
    return
}
if (!$Archive) { throw 'Expected an archive' }
if (($folder.Attributes -band [IO.FileAttributes]::ReparsePoint) -or $folder.GetFileSystemInfos().Length) { throw 'Expected a fresh private directory' }
$acl=New-Object Security.AccessControl.DirectorySecurity
$owner=[Security.Principal.WindowsIdentity]::GetCurrent().User
$acl.SetAccessRuleProtection($true,$false)
$acl.AddAccessRule([Security.AccessControl.FileSystemAccessRule]::new($owner,'FullControl','ContainerInherit,ObjectInherit','None','Allow'))
Set-Acl -LiteralPath $Directory -AclObject $acl
Add-Type -AssemblyName System.IO.Compression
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
