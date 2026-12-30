// SPDX-License-Identifier: MIT
// A per-user login launcher. Its only child is the sibling Agent runtime.
// Even an elevated installer or a machine with UAC off must not give the
// desktop worker administrator rights. Never fall back to the parent token.
using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.IO;
using System.IO.Pipes;
using System.Runtime.InteropServices;
using System.Security.AccessControl;
using System.Security.Principal;
using System.Text;
using System.Text.RegularExpressions;
using Microsoft.Win32.SafeHandles;

internal static class UserExecutor
{
    [StructLayout(LayoutKind.Sequential)] struct Sid { public IntPtr ptr; public uint attributes; }
    [StructLayout(LayoutKind.Sequential)] struct Startup
    {
        public int cb;
        public IntPtr reserved, desktop, title;
        public int x,y,xsize,ysize,xc,yc,fill,flags;
        public short show, reserved2;
        public IntPtr reserved3, input,output,error;
    }
    [StructLayout(LayoutKind.Sequential)] struct Child
    {
        public IntPtr process, thread;
        public int pid, tid;
    }
    [DllImport("kernel32.dll")] static extern bool CloseHandle(IntPtr h);
    [DllImport("kernel32.dll")] static extern bool GetNamedPipeServerSessionId(SafePipeHandle pipe, out uint session);
    [DllImport("advapi32.dll")] static extern bool CreateRestrictedToken(IntPtr source,
        uint flags,int count,ref Sid disable,int remove,IntPtr privileges,int restrict,IntPtr restrictSids,out IntPtr token);
    [DllImport("advapi32.dll")] static extern bool SetTokenInformation(IntPtr token,int kind,ref Sid label,int size);
    [DllImport("advapi32.dll")] static extern bool GetTokenInformation(IntPtr token,int kind,IntPtr buffer,int size,out int count);
    [DllImport("advapi32.dll",CharSet=CharSet.Unicode)] static extern bool CreateProcessAsUser(IntPtr token,
        string application,StringBuilder command,IntPtr process,IntPtr thread,bool inherit,uint flags,
        string environment,string cwd,ref Startup startup,out Child child);

    static readonly SecurityIdentifier Medium = new SecurityIdentifier("S-1-16-8192");
    static readonly SecurityIdentifier Admin = new SecurityIdentifier(WellKnownSidType.BuiltinAdministratorsSid, null);
    static IntPtr Copy(SecurityIdentifier sid)
    {
        byte[] bytes = new byte[sid.BinaryLength];
        sid.GetBinaryForm(bytes,0);
        IntPtr p = Marshal.AllocHGlobal(bytes.Length);
        Marshal.Copy(bytes,0,p,bytes.Length);
        return p;
    }
    static bool Ordinary(IntPtr token)
    {
        using (var who = new WindowsIdentity(token))
            if (new WindowsPrincipal(who).IsInRole(Admin)) return false;
        IntPtr p = Marshal.AllocHGlobal(128);
        try {
            int n;
            return GetTokenInformation(token,20,p,sizeof(uint),out n) && Marshal.ReadInt32(p)==0 &&
                GetTokenInformation(token,26,p,128,out n) && Marshal.ReadInt32(p)==0 &&
                GetTokenInformation(token,25,p,128,out n) && Medium.Equals(new SecurityIdentifier(Marshal.ReadIntPtr(p)));
        } finally { Marshal.FreeHGlobal(p); }
    }
    static int Start(IntPtr token,string id)
    {
        if (!Ordinary(token)) return 4;
        string root = AppDomain.CurrentDomain.BaseDirectory;
        string node = Path.Combine(root,"node.exe");
        // Pass neither arbitrary Node startup flags nor any model credentials.
        var env = new SortedDictionary<string,string>(StringComparer.OrdinalIgnoreCase);
        foreach (string key in new [] {"SystemRoot","WINDIR","SystemDrive","USERPROFILE","LOCALAPPDATA",
                "APPDATA","ProgramFiles","ProgramData","TEMP","TMP","HOMEDRIVE","HOMEPATH",
                "OPENCOT_HC_SOCKET","OPENCOT_HC_ID"}) {
            string value = Environment.GetEnvironmentVariable(key);
            if (!String.IsNullOrEmpty(value)) env.Add(key,value);
        }
        var block = new StringBuilder();
        foreach (var item in env) block.Append(item.Key).Append('=').Append(item.Value).Append('\0');
        block.Append('\0');
        var cmd = new StringBuilder("\"" + node + "\" src\\user-executor.mjs --worker " + id);
        var startup = new Startup {cb=Marshal.SizeOf(typeof(Startup))};
        Child child;
        // DETACHED_PROCESS avoids creating an interactive console. No parent
        // handles are inherited and all UI access remains at medium integrity.
        if (!CreateProcessAsUser(token,node,cmd,IntPtr.Zero,IntPtr.Zero,false,0x408,
                block.ToString(),root,ref startup,out child)) return 5;
        CloseHandle(child.thread);
        CloseHandle(child.process);
        return 0;
    }
    static bool TrustedPipe(string pipe,string service,WindowsIdentity who)
    {
        if (!Regex.IsMatch(pipe,@"\Aopencot-agent-[a-f0-9]{64}\z") ||
            !Regex.IsMatch(service,@"\AOpenCoTAgent-[a-f0-9]{20}\z")) return false;
        using (var client = new NamedPipeClientStream(".",pipe,PipeDirection.InOut,PipeOptions.None,
                    TokenImpersonationLevel.Identification)) {
            client.Connect(2500);
            uint session;
            if (!GetNamedPipeServerSessionId(client.SafePipeHandle,out session)) return false;
            var owner = client.GetAccessControl().GetOwner(typeof(SecurityIdentifier));
            return session==0 && owner.Equals(new NTAccount(@"NT SERVICE\"+service).Translate(typeof(SecurityIdentifier)));
        }
    }
    // A detached executor has no console to host Windows PowerShell. Query the
    // signed-in user's package registrations directly. Late binding avoids a
    // build dependency on a particular Windows SDK. Fail closed on old systems.
    static object Property(object obj,string name)
    {
        return obj.GetType().GetProperty(name).GetValue(obj,null);
    }
    static int CodexLocation()
    {
        const string family = "OpenAI.Codex_2p2nqsd0c76g0";
        Type type = Type.GetType("Windows.Management.Deployment.PackageManager, Windows.Management.Deployment, ContentType=WindowsRuntime",true);
        var find = type.GetMethod("FindPackagesForUser",new Type[]{typeof(string),typeof(string)});
        var packages = (System.Collections.IEnumerable)find.Invoke(Activator.CreateInstance(type),new object[]{"",family});
        string location = null;
        foreach (object item in packages) {
            object id = Property(item,"Id"), status = Property(item,"Status");
            if ((string)Property(id,"FamilyName")!=family ||
                Property(item,"SignatureKind").ToString()!="Store" ||
                !(bool)status.GetType().GetMethod("VerifyIsOK").Invoke(status,null)) continue;
            string full = (string)Property(id,"FullName");
            if (!Regex.IsMatch(full,@"\AOpenAI\.Codex_[0-9.]+_x64__2p2nqsd0c76g0\z")) continue;
            if (location!=null) return 8;
            location = (string)Property(Property(item,"InstalledLocation"),"Path");
            if (Path.GetFileName(location)!=full) return 8;
        }
        if (String.IsNullOrEmpty(location)) return 8;
        byte[] bytes = Encoding.UTF8.GetBytes(location);
        using (Stream output = Console.OpenStandardOutput()) output.Write(bytes,0,bytes.Length);
        return 0;
    }
    static int Main(string[] args)
    {
        try {
            using (var who = WindowsIdentity.GetCurrent()) {
                if (!Environment.UserInteractive || Process.GetCurrentProcess().SessionId==0 ||
                    who.IsSystem || who.IsAnonymous || who.IsGuest || who.User==null) return 2;
                if (args.Length==1 && args[0]=="--verify") return Ordinary(who.Token) ? 0 : 4;
                if (args.Length==1 && args[0]=="--codex-location")
                    return Ordinary(who.Token) ? CodexLocation() : 4;
                if (args.Length==3 && args[0]=="--pipe") return Ordinary(who.Token) && TrustedPipe(args[1],args[2],who) ? 0 : 7;
                if (args.Length!=2 || args[0]!="--login" || !Regex.IsMatch(args[1],@"\A[a-f0-9]{32}\z")) return 2;
                if (Ordinary(who.Token)) return Start(who.Token,args[1]);
                if (!new WindowsPrincipal(who).IsInRole(Admin)) return 4;
                IntPtr restricted=IntPtr.Zero;
                var disable = new Sid {ptr=Copy(Admin)};
                var label = new Sid {ptr=Copy(Medium),attributes=0x20};
                try {
                    // DISABLE_MAX_PRIVILEGE and LUA_TOKEN plus deny-only
                    // Administrators. A medium label alone can leave
                    // TokenElevation set when UAC is disabled.
                    const uint disableMaxPrivilege = 1, luaToken = 4;
                    if (!CreateRestrictedToken(who.Token,disableMaxPrivilege | luaToken,1,ref disable,0,IntPtr.Zero,0,IntPtr.Zero,out restricted) ||
                        !SetTokenInformation(restricted,25,ref label,Marshal.SizeOf(typeof(Sid))+Medium.BinaryLength))
                        return 3;
                    return Start(restricted,args[1]);
                } finally {
                    if (restricted!=IntPtr.Zero) CloseHandle(restricted);
                    Marshal.FreeHGlobal(disable.ptr);
                    Marshal.FreeHGlobal(label.ptr);
                }
            }
        } catch { return 6; }
    }
}
