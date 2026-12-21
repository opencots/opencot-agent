// SPDX-License-Identifier: MIT
using System;
using System.Diagnostics;
using System.IO;
using System.IO.Pipes;
using System.Runtime.InteropServices;
using System.Security.AccessControl;
using System.Security.Principal;
using System.ServiceProcess;
using System.Text.RegularExpressions;
using System.Threading;
using Microsoft.Win32.SafeHandles;

namespace OpenCoT {
    // Keep Node and all descendants in a kill-on-close job. The child waits for a
    // private stdin handshake before starting host-core, so assignment cannot race it.
    sealed class Job : IDisposable {
        [DllImport("kernel32.dll", SetLastError=true)]
        static extern SafeFileHandle CreateJobObject(IntPtr attributes, string name);
        [DllImport("kernel32.dll", SetLastError=true)]
        static extern bool SetInformationJobObject(SafeFileHandle job, int kind, byte[] buffer, int length);
        [DllImport("kernel32.dll", SetLastError=true)]
        static extern bool AssignProcessToJobObject(SafeFileHandle job, IntPtr process);
        readonly SafeFileHandle handle = CreateJobObject(IntPtr.Zero, null);

        public Job() {
            // x64 JOBOBJECT_EXTENDED_LIMIT_INFORMATION, BasicLimitInformation.LimitFlags
            var limits = new byte[144];
            BitConverter.GetBytes(0x2000).CopyTo(limits, 16); // JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
            if (handle.IsInvalid || !SetInformationJobObject(handle, 9, limits, limits.Length))
                throw new System.ComponentModel.Win32Exception();
        }
        public void Attach(Process p) {
            if (!AssignProcessToJobObject(handle, p.Handle)) throw new System.ComponentModel.Win32Exception();
        }
        public void Dispose() { handle.Dispose(); }
    }

    sealed class Host : ServiceBase {
        readonly string dir, home, log;
        readonly SecurityIdentifier owner;
        readonly object gate = new object();
        readonly Stopwatch clock = Stopwatch.StartNew();
        long heartbeat;
        volatile bool stopping;
        Process worker;
        Job job;

        internal Host(string directory) {
            dir = directory;
            ServiceName = new DirectoryInfo(dir).Name;
            var info = File.ReadAllLines(Path.Combine(dir, Manager.Metadata), Manager.Utf8);
            home = info[0];
            owner = new SecurityIdentifier(info[1]);
            log = Path.Combine(home, "service.log");
            CanShutdown = true;
            AutoLog = false;
        }

        // Log only known state transitions. Never forward stderr, payloads or command lines.
        void Record(string text) {
            lock (gate) {
                try {
                    if (File.Exists(log) && new FileInfo(log).Length > 131072) {
                        File.Copy(log, log + ".1", true);
                        File.Delete(log);
                    }
                    File.AppendAllText(log, DateTime.UtcNow.ToString("o") + " " + text + "\n", Manager.Utf8);
                } catch (IOException) { } catch (UnauthorizedAccessException) { }
            }
        }

        protected override void OnStart(string[] args) {
            try {
                if (Manager.ManualStop(ServiceName)) {
                    Record("skipped-queued-restart");
                    ThreadPool.QueueUserWorkItem(delegate { Thread.Sleep(300); Stop(); });
                    return;
                }
                Record("host-start");
                var start = new ProcessStartInfo(Path.Combine(dir, "node.exe"), @"src\managed.mjs");
                start.UseShellExecute = false;
                start.CreateNoWindow = true;
                start.WorkingDirectory = dir;
                start.RedirectStandardInput = start.RedirectStandardOutput = start.RedirectStandardError = true;
                foreach (var key in new [] { "NODE_OPTIONS", "NODE_PATH", "NODE_V8_COVERAGE", "OPENCOT_AGENT_API_KEY", "OPENCOT_AGENT_TELEGRAM_TOKEN" })
                    start.EnvironmentVariables.Remove(key);
                job = new Job();
                worker = new Process { StartInfo = start };
                worker.OutputDataReceived += Line;
                worker.ErrorDataReceived += delegate { };
                worker.Start();
                job.Attach(worker);
                worker.BeginOutputReadLine();
                worker.BeginErrorReadLine();
                worker.StandardInput.WriteLine(Convert.ToBase64String(Manager.Utf8.GetBytes(home)));
                worker.StandardInput.WriteLine(Manager.Unseal(dir, ServiceName));
                worker.StandardInput.Flush();
                ThreadPool.QueueUserWorkItem(Watch);
            } catch { Fail("host-start-error"); }
        }

        void Line(object sender, DataReceivedEventArgs e) {
            if (stopping || e.Data == null) return;
            if (e.Data == "heartbeat") { Interlocked.Exchange(ref heartbeat, clock.ElapsedMilliseconds); return; }
            if (Regex.IsMatch(e.Data, @"\Aready opencot-agent-[a-f0-9]{64}\z")) {
                try {
                    // The local CLI runs under the installing user's SID. Retain the
                    // virtual account's ACL and add just that user to the existing pipe.
                    using (var pipe = new NamedPipeClientStream(".", e.Data.Substring(6),
                        PipeAccessRights.ReadWrite | PipeAccessRights.ChangePermissions, PipeOptions.None,
                        TokenImpersonationLevel.Identification, HandleInheritability.None)) {
                        pipe.Connect(5000);
                        var acl = new PipeSecurity();
                        acl.AddAccessRule(new PipeAccessRule(new SecurityIdentifier(WellKnownSidType.NetworkSid, null),
                            PipeAccessRights.FullControl, AccessControlType.Deny));
                        acl.AddAccessRule(new PipeAccessRule(WindowsIdentity.GetCurrent().User, PipeAccessRights.FullControl,
                            AccessControlType.Allow));
                        acl.AddAccessRule(new PipeAccessRule(owner, PipeAccessRights.ReadWrite |
                            PipeAccessRights.Synchronize | PipeAccessRights.CreateNewInstance, AccessControlType.Allow));
                        pipe.SetAccessControl(acl);
                    }
                    Record("ready");
                } catch (Exception ex) { Fail("pipe-access-error " + ex.GetType().Name + " " + ex.HResult); }
            } else if (e.Data == "profile-changed" || e.Data == "worker-start-error" ||
                       e.Data == "kernel-recovering" || e.Data == "kernel-ready" || e.Data == "kernel-timeout") {
                Record(e.Data);
            }
        }

        void Watch(object unused) {
            while (!stopping) {
                if (worker.WaitForExit(1000)) { worker.WaitForExit(); Fail("worker-exit"); return; }
                if (clock.ElapsedMilliseconds - Interlocked.Read(ref heartbeat) > 60000) {
                    Fail("worker-timeout"); return;
                }
            }
        }

        void Fail(string reason) {
            if (stopping) return;
            Record(reason);
            // Exit without reporting SERVICE_STOPPED so SCM applies the failure policy.
            if (!stopping) Environment.Exit(1);
        }

        protected override void OnShutdown() { OnStop(); }
        protected override void OnStop() {
            stopping = true;
            if (worker == null) return;
            Record("stop-request");
            try {
                worker.StandardInput.WriteLine("stop");
                worker.StandardInput.Close();
                if (!worker.WaitForExit(15000)) Record("forced-stop");
            } catch (IOException) { } catch (InvalidOperationException) { }
            finally {
                job.Dispose();
                Record("stopped");
            }
        }
    }
}
