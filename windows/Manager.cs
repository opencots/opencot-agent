// SPDX-License-Identifier: MIT
// Compiled with the Windows .NET Framework compiler. No external service wrapper.
using System;
using System.ComponentModel;
using System.Diagnostics;
using System.IO;
using System.Linq;
using System.Security.AccessControl;
using System.Security.Cryptography;
using System.Security.Principal;
using System.ServiceProcess;
using System.Text;
using System.Text.RegularExpressions;
using System.Web.Script.Serialization;
using Microsoft.Win32;

namespace OpenCoT {
    sealed class Deployment {
        public string Name { get; set; }
        public string Home { get; set; }
        public string Node { get; set; }
        public string Version { get; set; }
        public string Payload { get; set; }
    }

    static class Manager {
        static readonly JavaScriptSerializer Json = new JavaScriptSerializer();
        internal static readonly Encoding Utf8 = new UTF8Encoding(false);
        static readonly string Programs = Environment.GetFolderPath(Environment.SpecialFolder.ProgramFiles);
        static readonly string Source = Path.GetDirectoryName(typeof(Manager).Assembly.Location);
        static string name, home, root, image, account;
        static SecurityIdentifier sid;
        const string HostFile = "opencot-service.exe";
        const string KeyFile = "credentials.bin";
        internal const string Metadata = "deployment.txt";
        const string Services = @"SYSTEM\CurrentControlSet\Services\";
        const string Hold = "OpenCoTManualStop";

        public static int Main(string[] args) {
            if (args.Length == 0 && !Environment.UserInteractive) {
                ServiceBase.Run(new Host(Source));
                return 0;
            }
            try {
                Console.OutputEncoding = Utf8;
                if (args.Length != 1) throw new ArgumentException("Use opencot-agent service.");
                string action = args[0];
                Deployment d;
                using (var r = new StreamReader(Console.OpenStandardInput(), Utf8))
                    d = Json.Deserialize<Deployment>(r.ReadToEnd());
                name = d.Name;
                if (!Regex.IsMatch(name, @"\AOpenCoTAgent-[a-f0-9]{20}\z")) throw new ArgumentException("Invalid service name.");
                root = Path.Combine(Programs, name);
                image = "\"" + Path.Combine(root, HostFile) + "\"";
                account = @"NT SERVICE\" + name;
                home = Path.GetFullPath(d.Home);
                if (action == "profiles") {
                    ProtectInstances();
                    Console.WriteLine("{\"ok\":true}");
                    return 0;
                }
                if (action != "status" && !new WindowsPrincipal(WindowsIdentity.GetCurrent()).IsInRole(WindowsBuiltInRole.Administrator))
                    throw new InvalidOperationException("Run this service command in an elevated Windows terminal.");
                if (action == "status") { Manage(action, d); return 0; }
                using (var guard = new System.Threading.Mutex(false, @"Global\" + name + "-admin")) {
                    try { if (!guard.WaitOne(10000)) throw new InvalidOperationException("Service management is busy."); }
                    catch (System.Threading.AbandonedMutexException) { }
                    try { Manage(action, d); }
                    finally { guard.ReleaseMutex(); }
                }
                return 0;
            } catch (Exception e) {
                Console.Error.WriteLine(e.GetBaseException().Message);
                return 1;
            }
        }

        // Use only fixed verbs, a validated name and system-generated paths. Never invoke a shell.
        static void Sc(string verb, string options) {
            var p = new ProcessStartInfo(Path.Combine(Environment.SystemDirectory, "sc.exe"),
                verb + " " + name + " " + options);
            p.CreateNoWindow = true;
            p.UseShellExecute = false;
            p.RedirectStandardOutput = true;
            using (var child = Process.Start(p)) {
                child.StandardOutput.ReadToEnd();
                child.WaitForExit();
                if (child.ExitCode != 0) throw new InvalidOperationException("Service " + verb + " failed (" +
                    child.ExitCode + "): " + new Win32Exception(child.ExitCode).Message);
            }
        }

        static bool Installed(out bool auto) {
            auto = false;
            using (var k = Registry.LocalMachine.OpenSubKey(Services + name)) {
                if (k == null) return false;
                if (!String.Equals(k.GetValue("ImagePath") as string, image, StringComparison.OrdinalIgnoreCase) ||
                    !String.Equals(k.GetValue("ObjectName") as string, account, StringComparison.OrdinalIgnoreCase))
                    throw new InvalidOperationException("Service registration belongs to another executable or account.");
                auto = (int)k.GetValue("Start") == 2;
                return true;
            }
        }

        // SCM cannot cancel an already queued restart. Cover the longest retry,
        // but never suppress an explicit CLI start or the next system boot.
        static void HoldRecovery(bool hold) {
            using (var k = Registry.LocalMachine.OpenSubKey(Services + name, true)) {
                if (!hold) { k.DeleteSubKey(Hold, false); return; }
                using (var marker = k.CreateSubKey(Hold, RegistryKeyPermissionCheck.ReadWriteSubTree, RegistryOptions.Volatile))
                    marker.SetValue("Until", DateTime.UtcNow.AddSeconds(65).Ticks, RegistryValueKind.QWord);
            }
        }

        internal static bool ManualStop(string serviceName) {
            using (var k = Registry.LocalMachine.OpenSubKey(Services + serviceName + "\\" + Hold))
                return k != null && (long)k.GetValue("Until", 0L) > DateTime.UtcNow.Ticks;
        }

        static void Manage(string action, Deployment d) {
            bool auto, installed = Installed(out auto);
            if (action == "install") {
                if (installed) throw new InvalidOperationException("Service already installed.");
                Install(d);
                installed = Installed(out auto);
            } else if (action != "status" && !installed) {
                if (action != "uninstall") throw new InvalidOperationException("Service not installed.");
            } else if (installed && action != "status") {
                CheckDirectory(root);
                if (!String.Equals(File.ReadAllLines(Path.Combine(root, Metadata), Utf8)[0], home, StringComparison.OrdinalIgnoreCase))
                    throw new InvalidOperationException("Service profile mismatch.");
                using (var ctl = new ServiceController(name)) {
                    if (action == "stop" || action == "restart" || action == "start" || action == "uninstall")
                        HoldRecovery(action == "stop");
                    if (action == "uninstall" || action == "stop" || action == "restart") {
                        if (ctl.Status != ServiceControllerStatus.Stopped) {
                            if (ctl.Status != ServiceControllerStatus.StopPending) ctl.Stop();
                            ctl.WaitForStatus(ServiceControllerStatus.Stopped, TimeSpan.FromSeconds(40));
                        }
                    }
                    switch (action) {
                        case "uninstall":
                            sid = (SecurityIdentifier)new NTAccount(account).Translate(typeof(SecurityIdentifier));
                            GrantHome(false);
                            Sc("delete", "");
                            RemoveSnapshot();
                            installed = auto = false;
                            break;
                        case "refresh":
                            if (ctl.Status != ServiceControllerStatus.Stopped) throw new InvalidOperationException("Stop the service before refreshing credentials.");
                            Seal(d);
                            break;
                        case "enable": case "disable":
                            auto = action == "enable";
                            Sc("config", "start= " + (auto ? "auto" : "demand"));
                            break;
                        case "start": case "restart":
                            if (ctl.Status == ServiceControllerStatus.StopPending)
                                ctl.WaitForStatus(ServiceControllerStatus.Stopped, TimeSpan.FromSeconds(35));
                            if (ctl.Status == ServiceControllerStatus.Stopped) ctl.Start();
                            ctl.WaitForStatus(ServiceControllerStatus.Running, TimeSpan.FromSeconds(20));
                            break;
                        case "stop": break;
                        default: throw new ArgumentException("Unknown service command.");
                    }
                }
            }
            string state = "absent";
            if (installed) using (var ctl = new ServiceController(name)) state = ctl.Status.ToString().ToLowerInvariant();
            Console.WriteLine(Json.Serialize(new { name, account, installed, autoStart = auto, state }));
        }

        static void CheckDirectory(string path) {
            if ((File.GetAttributes(path) & FileAttributes.ReparsePoint) != 0)
                throw new InvalidOperationException("Refusing a linked service directory.");
        }

        static FileSystemAccessRule Access(SecurityIdentifier id, FileSystemRights rights) {
            return new FileSystemAccessRule(id, rights, InheritanceFlags.ObjectInherit | InheritanceFlags.ContainerInherit,
                PropagationFlags.None, AccessControlType.Allow);
        }

        // A service grant on the legacy profile is inherited by its descendants.
        // Protect this boundary before creating the first named instance. Do not
        // rewrite an existing ACL or touch an existing service registration.
        static void ProtectInstances() {
            if (home.StartsWith(@"\\") || Path.GetPathRoot(home) == home)
                throw new InvalidOperationException("Use a local agent profile.");
            CheckDirectory(home);
            string folder = Path.Combine(home, "instances");
            var user = WindowsIdentity.GetCurrent().User;
            var system = new SecurityIdentifier(WellKnownSidType.LocalSystemSid, null);
            var admins = new SecurityIdentifier(WellKnownSidType.BuiltinAdministratorsSid, null);
            if (!Directory.Exists(folder)) {
                var acl = new DirectorySecurity();
                acl.SetAccessRuleProtection(true, false);
                foreach (var id in new[] {user, system, admins})
                    acl.AddAccessRule(Access(id, FileSystemRights.FullControl));
                Directory.CreateDirectory(folder, acl);
            }
            CheckDirectory(folder);
            var current = Directory.GetAccessControl(folder);
            if (!current.AreAccessRulesProtected) throw new InvalidOperationException("Unprotected instances directory.");
            foreach (FileSystemAccessRule rule in current.GetAccessRules(true, true, typeof(SecurityIdentifier))) {
                var id = (SecurityIdentifier)rule.IdentityReference;
                if (rule.AccessControlType == AccessControlType.Allow &&
                    !id.Equals(user) && !id.Equals(system) && !id.Equals(admins))
                    throw new InvalidOperationException("Shared instances directory.");
            }
        }

        static void GrantHome(bool grant) {
            if (!grant && !Directory.Exists(home)) return;
            CheckDirectory(home);
            var security = Directory.GetAccessControl(home);
            var rule = Access(sid, FileSystemRights.Modify);
            if (grant) security.AddAccessRule(rule);
            else security.RemoveAccessRuleSpecific(rule);
            Directory.SetAccessControl(home, security);
        }

        static void Install(Deployment d) {
            if (home.StartsWith(@"\\") || !File.Exists(Path.Combine(home, "config.json")) ||
                Path.GetPathRoot(home) == home) throw new InvalidOperationException("Use an initialized local agent directory.");
            CheckDirectory(home);
            var rules = Directory.GetAccessControl(home).GetAccessRules(true, true, typeof(SecurityIdentifier));
            foreach (FileSystemAccessRule rule in rules) {
                var id = (SecurityIdentifier)rule.IdentityReference;
                if (rule.AccessControlType == AccessControlType.Allow &&
                    (rule.FileSystemRights & (FileSystemRights.ReadData | FileSystemRights.WriteData | FileSystemRights.Delete)) != 0 &&
                    (id.IsWellKnown(WellKnownSidType.WorldSid) || id.IsWellKnown(WellKnownSidType.BuiltinUsersSid) ||
                     id.IsWellKnown(WellKnownSidType.AuthenticatedUserSid)))
                    throw new InvalidOperationException("Shared profile directory. Use a private --home under your Windows user profile.");
            }
            if (Directory.Exists(root) || File.Exists(root)) throw new InvalidOperationException("Service installation path already exists: " + root);
            var security = new DirectorySecurity();
            security.SetAccessRuleProtection(true, false);
            foreach (var role in new [] { WellKnownSidType.BuiltinAdministratorsSid, WellKnownSidType.LocalSystemSid })
                security.AddAccessRule(Access(new SecurityIdentifier(role, null), FileSystemRights.FullControl));
            Directory.CreateDirectory(root, security);
            bool created = false, granted = false;
            try {
                CheckDirectory(root);
                // Deploy a private, read-only snapshot. The npm tree and per-user Node
                // version manager need not be accessible to the virtual service account.
                Sc("create", "binPath= \"\\\"" + Path.Combine(root, HostFile) +
                    "\\\"\" start= demand obj= \"" + account + "\"");
                created = true;
                sid = (SecurityIdentifier)new NTAccount(account).Translate(typeof(SecurityIdentifier));
                security.AddAccessRule(Access(sid, FileSystemRights.ReadAndExecute));
                Directory.SetAccessControl(root, security);
                string pkg = Path.GetDirectoryName(Source);
                File.Copy(Path.Combine(Source, HostFile), Path.Combine(root, HostFile));
                File.Copy(d.Node, Path.Combine(root, "node.exe"));
                File.Copy(Path.Combine(pkg, "package.json"), Path.Combine(root, "package.json"));
                Directory.CreateDirectory(Path.Combine(root, "src"));
                Directory.CreateDirectory(Path.Combine(root, "runtime"));
                var updates = Directory.CreateDirectory(Path.Combine(root, "updates"));
                var permissions = updates.GetAccessControl();
                permissions.AddAccessRule(Access(sid, FileSystemRights.Modify));
                updates.SetAccessControl(permissions);
                foreach (string js in Directory.GetFiles(Path.Combine(pkg, "src"), "*.mjs"))
                    File.Copy(js, Path.Combine(root, "src", Path.GetFileName(js)));
                foreach (string f in new [] { "opencot-host-core.exe", "platform.json" })
                    File.Copy(Path.Combine(Source, f), Path.Combine(root, "runtime", f));
                foreach (string f in new [] { "opencot-remote.exe", "opencot-remote-LICENSES.txt" })
                    if (File.Exists(Path.Combine(Source, f)))
                        File.Copy(Path.Combine(Source, f), Path.Combine(root, "runtime", f));
                File.WriteAllLines(Path.Combine(root, Metadata), new [] { home, WindowsIdentity.GetCurrent().User.Value }, Utf8);
                Seal(d);
                GrantHome(true);
                granted = true;
                Sc("privs", "SeChangeNotifyPrivilege");
                Sc("failure", "reset= 3600 actions= restart/5000/restart/15000/restart/60000");
                Sc("description", "\"OpenCoT Agent " + new Version(d.Version) + " - dedicated background service\"");
                Sc("config", "start= auto");
            } catch {
                if (granted) GrantHome(false);
                if (created) Sc("delete", "");
                RemoveSnapshot();
                throw;
            }
        }

        static void Seal(Deployment d) {
            var target = Path.Combine(root, KeyFile);
            byte[] encrypted = ProtectedData.Protect(Convert.FromBase64String(d.Payload), Utf8.GetBytes(name), DataProtectionScope.LocalMachine);
            if (!File.Exists(target)) File.WriteAllBytes(target, encrypted);
            else {
                File.WriteAllBytes(target + ".tmp", encrypted);
                File.Replace(target + ".tmp", target, null);
            }
        }

        internal static string Unseal(string dir, string serviceName) {
            return Convert.ToBase64String(ProtectedData.Unprotect(File.ReadAllBytes(Path.Combine(dir, KeyFile)),
                Utf8.GetBytes(serviceName), DataProtectionScope.LocalMachine));
        }

        // Only remove deployed files in our protected, verified Program Files directory.
        static void RemoveSnapshot() {
            CheckDirectory(root);
            string updates = Path.Combine(root, "updates");
            if (Directory.Exists(updates)) RemoveCache(updates);
            foreach (var f in new [] { KeyFile, KeyFile + ".tmp", Metadata, "node.exe", "package.json", HostFile })
                File.Delete(Path.Combine(root, f));
            foreach (string folder in new [] { "src", "runtime" }) {
                var path = Path.Combine(root, folder);
                if (!Directory.Exists(path)) continue;
                CheckDirectory(path);
                if (folder == "src") foreach (string js in Directory.GetFiles(path, "*.mjs")) File.Delete(js);
                else foreach (string f in new [] { "opencot-host-core.exe", "platform.json", "opencot-remote.exe", "opencot-remote-LICENSES.txt" }) File.Delete(Path.Combine(path, f));
                Directory.Delete(path);
            }
            Directory.Delete(root);
        }

        static void RemoveCache(string path) {
            // Only descend within this deployment. A service-writable subtree
            // must never redirect elevated uninstall to another directory.
            CheckDirectory(path);
            foreach (string folder in Directory.GetDirectories(path)) {
                if ((File.GetAttributes(folder) & FileAttributes.ReparsePoint) == 0) RemoveCache(folder);
                else Directory.Delete(folder);
            }
            foreach (string file in Directory.GetFiles(path)) File.Delete(file);
            Directory.Delete(path);
        }
    }
}
