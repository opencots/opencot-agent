// SPDX-License-Identifier: MIT
using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.IO;
using System.Text;
using System.Threading;
using System.Threading.Tasks;
using System.Web.Script.Serialization;

namespace OpenCoT {
    // The bridge accepts only the local pet protocol. Conversation data,
    // prompts, and session ids never go on a command line or in pet.json.
    internal sealed class PetItem {
        public object task {get;set;}
        public string session { get; set; }
        public string id { get; set; }
        public string name { get; set; }
        public string[] inputs { get; set; }
        public string kind { get; set; }
        public string model { get; set; }
        public string title { get; set; }
        public string detail { get; set; }
        public string role { get; set; }
        public string text { get; set; }
        public string retry { get; set; }
        public string[] choices { get; set; }
        public string taskId { get; set; }
        public string accent { get; set; }
    }
    internal sealed class PetConfig {
        public bool enabled { get; set; }
        public string character { get; set; }
        public int? x { get; set; }
        public int? y { get; set; }
        public bool topmost { get; set; }
        public string session { get; set; }
        public bool notifications { get; set; }
        public PetItem[] themes { get; set; }
    }
    internal sealed class PetData {
        public int start {get;set;}
        public int line {get;set;}
        public int total {get;set;}
        public string[] lines {get;set;}
        public SetupCard card {get;set;}
        public string folder {get;set;}
        public bool folderBound {get;set;}
        public bool hasSetup {get;set;}
        public string[] inputs { get; set; }
        public int ownerPending { get; set; }
        public string ownerName { get; set; }
        public bool accountOffline { get; set; }
        public bool loginNeeded { get; set; }
        public string challenge { get; set; }
        public bool recoverable { get; set; }
        public string boot { get; set; }
        public int rev { get; set; }
        public bool busy { get; set; }
        public bool canRun { get; set; }
        public string taskId { get; set; }
        public string approvalId { get; set; }
        public string draftId { get; set; }
        public bool draftSent { get; set; }
        public string workState { get; set; }
        public string reply { get; set; }
        public string status { get; set; }
        public string text { get; set; }
        public string current { get; set; }
        public string model { get; set; }
        public string state { get; set; }
        public PetItem[] items { get; set; }
        public PetItem[] messages { get; set; }
        public PetItem[] approvals { get; set; }
        public PetItem[] notifications { get; set; }
    }

    internal sealed class PetBridge : IDisposable {
        sealed class Response {
            public int id { get; set; }
            public bool ok { get; set; }
            public object data { get; set; }
            public string error { get; set; }
        }
        readonly Dictionary<int,TaskCompletionSource<Response>> active=new Dictionary<int,TaskCompletionSource<Response>>();
        readonly SemaphoreSlim writes=new SemaphoreSlim(1,1);
        Process process;
        int number;
        bool closed;
        static JavaScriptSerializer Json() {
            return new JavaScriptSerializer { MaxJsonLength=16*1024*1024,RecursionLimit=32 };
        }
        static IOException Interrupted() {
            return new IOException("与本机助手断开连接，已发送的内容请先核对历史。");
        }
        // All bridge access, including continuations, runs on the tray UI
        // thread. Reads are independent of sends so a slow turn can be stopped.
        async void Listen(Process p) {
            try {
                var reader=p.StandardOutput;
                while(p==process&&!closed) {
                    var line=await reader.ReadLineAsync();
                    if(line==null||process!=p) break;
                    var msg=Json().Deserialize<Response>(line);
                    TaskCompletionSource<Response> t;
                    if(active.TryGetValue(msg.id,out t))t.TrySetResult(msg);
                }
            } catch(Exception) { /* A failed bridge is recreated only on the next request. */ }
            finally { if(process==p) End(); }
        }
        Process Start() {
            if(closed)throw Interrupted();
            if(process==null) {
                var info=Agent.ProcessInfo("windows/pet.mjs");
                info.RedirectStandardInput=true;
                process=Process.Start(info);
                process.BeginErrorReadLine();
                Listen(process);
            }
            return process;
        }
        async Task<T> Request<T>(string op,object args,int timeout) where T:class {
            var id=++number;
            var json=Json();
            var packet=args==null ? new Dictionary<string,object>() : json.Deserialize<Dictionary<string,object>>(json.Serialize(args));
            packet["op"]=op;
            packet["id"]=id;
            var bytes=Encoding.UTF8.GetBytes(json.Serialize(packet)+"\n");
            Process p=Start();
            var t=new TaskCompletionSource<Response>(TaskCreationOptions.RunContinuationsAsynchronously);
            active.Add(id,t);
            try {
                await writes.WaitAsync();
                try {
                    if(p!=process||p==null)throw Interrupted();
                    var pipe=p.StandardInput.BaseStream;
                    await pipe.WriteAsync(bytes,0,bytes.Length);
                    await pipe.FlushAsync();
                } catch {
                    if(p==process)End();
                    throw Interrupted();
                } finally { writes.Release(); }
                using(var limit=new CancellationTokenSource()) {
                    if(await Task.WhenAny(t.Task,Task.Delay(timeout,limit.Token))!=t.Task)
                        throw new TimeoutException("等待超时。若已发送，请查看会话记录。");
                    limit.Cancel();
                }
                var result=await t.Task;
                if(!result.ok) throw new InvalidOperationException(String.IsNullOrWhiteSpace(result.error)?"操作未完成，请打开控制台核对。":result.error);
                if(result.data==null)throw Interrupted();
                return json.ConvertToType<T>(result.data);
            } finally { active.Remove(id); }
        }
        internal Task<PetData> Call(string op,object args=null) {
            return Request<PetData>(op,args,op=="send"||op=="setup-act"?390000:op=="progress"?6000:op=="history"||op=="models"?80000:25000);
        }
        internal Task<PetConfig> Config(object patch=null) {
            return Request<PetConfig>(patch==null?"get":"set",patch==null?null:new {patch},12000);
        }
        void End() {
            var p=process;
            process=null;
            foreach(var t in active.Values)t.TrySetException(Interrupted());
            active.Clear();
            if(p==null)return;
            try {
                p.StandardInput.Close();
                if(!p.WaitForExit(450))p.Kill();
            } catch(InvalidOperationException) { }
            catch(IOException) { }
            catch(System.ComponentModel.Win32Exception) { }
            finally { p.Dispose(); }
        }
        internal void Park(){if(active.Count==0)End();}
        public void Dispose() { closed=true; End(); }
    }
}
