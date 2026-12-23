// SPDX-License-Identifier: MIT
using System;
using System.Diagnostics;
using System.Drawing;
using System.IO;
using System.Linq;
using System.Web.Script.Serialization;
using System.Windows.Forms;
using Microsoft.Web.WebView2.Core;
using Microsoft.Web.WebView2.WinForms;

namespace OpenCoT {
    internal sealed partial class PetConversation {
        const string Page="https://pet.opencot.invalid/pet.html";
        WebView2 view;
        internal CoreWebView2 Reader {get{return ReaderReady?view.CoreWebView2:null;}}
        internal bool ReaderReady {get;private set;}
        bool readerTail=true;
        int revision;
        string portrait,shown;
        PetBridge client;
        Func<string> thread;
        Action<string[]> dropped;
        readonly JavaScriptSerializer json=new JavaScriptSerializer{MaxJsonLength=32*1024*1024};
        sealed class ActionData {
            public int revision {get;set;}
            public string action {get;set;}
            public string id {get;set;}
            public string taskId {get;set;}
            public string location {get;set;}
            public string text {get;set;}
            public string url {get;set;}
            public bool at {get;set;}
            public int ticket {get;set;}
            public int index {get;set;}
            public int choice {get;set;}
        }
        internal void EnableReader(PetBridge bridge,Func<string> session,Action<string[]> files) {
            client=bridge;thread=session;dropped=files;
            if(IsHandleCreated)StartReader();
            else HandleCreated+=(s,e)=>{if(view==null)StartReader();};
        }
        void Plain(){
            ReaderReady=false;
            if(view!=null){view.Dispose();view=null;}
            if(!IsDisposed){layout=true;Invalidate();}
        }
        async void StartReader(){
            try {
                string dir=Path.Combine(Agent.Root,"src","web");
                if(!File.Exists(Path.Combine(dir,"pet.html")))return;
                string profile;
                using(var hash=System.Security.Cryptography.SHA256.Create())
                    profile=BitConverter.ToString(hash.ComputeHash(System.Text.Encoding.UTF8.GetBytes(Path.GetFullPath(Agent.Home).ToUpperInvariant())),0,12);
                var cache=Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData),"OpenCoT-Agent","Reader",profile);
                if(File.Exists(Path.Combine(Agent.Home,"pet-fixture-marker")))cache=Path.Combine(Agent.Home,"reader");
                view=new WebView2{Dock=DockStyle.Fill,Visible=false,AllowExternalDrop=true};
                Controls.Add(view);
                var env=await CoreWebView2Environment.CreateAsync(null,cache);
                if(IsDisposed||view==null)return;
                await view.EnsureCoreWebView2Async(env);
                if(IsDisposed||view==null)return;
                var core=view.CoreWebView2;
                core.Settings.AreDevToolsEnabled=false;
                core.Settings.AreHostObjectsAllowed=false;
                core.Settings.IsStatusBarEnabled=false;
                core.Settings.IsPasswordAutosaveEnabled=false;
                core.Settings.IsGeneralAutofillEnabled=false;
                core.Settings.IsBuiltInErrorPageEnabled=false;
                core.Settings.AreDefaultContextMenusEnabled=false;
                core.NewWindowRequested+=(s,e)=>e.Handled=true;
                core.DownloadStarting+=(s,e)=>e.Cancel=true;
                core.PermissionRequested+=(s,e)=>e.State=CoreWebView2PermissionState.Deny;
                core.NavigationStarting+=(s,e)=>e.Cancel=e.Uri!=Page;
                core.ProcessFailed+=(s,e)=>{if(!IsDisposed)BeginInvoke(new Action(Plain));};
                core.SetVirtualHostNameToFolderMapping("pet.opencot.invalid",dir,CoreWebView2HostResourceAccessKind.Deny);
                core.WebMessageReceived+=ReaderMessage;
                core.Navigate(Page);
            } catch(Exception){Plain();}
        }
        void SetPortrait(Image image){
            if(image==null)return;
            using(var buffer=new MemoryStream()){
                image.Save(buffer,System.Drawing.Imaging.ImageFormat.Png);
                portrait="data:image/png;base64,"+Convert.ToBase64String(buffer.ToArray());
            }
        }
        void RefreshReader(bool follow){
            if(!ReaderReady||IsDisposed)return;
            try{
                shown=thread();
                revision++;
                var rows=messages.Select(m=>new{id=m.Id,taskId=m.TaskId,task=m.Task,mine=m.Mine,text=m.Text,choices=m.Choices,kind=m.Kind}).ToArray();
                Reader.PostWebMessageAsJson(json.Serialize(new{thread=shown,revision,title,follow,avatar=portrait,rows}));
                portrait=null;
            }catch(Exception){Plain();}
        }
        void Receipt(int ticket,bool ok,object result){
            if(ReaderReady&&!IsDisposed)Reader.PostWebMessageAsJson(json.Serialize(new{ticket,ok,result}));
        }
        async void ReaderMessage(object sender,CoreWebView2WebMessageReceivedEventArgs e){
            ActionData a=null;
            try {
                if(IsDisposed||e.Source!=Page||view==null)return;
                a=json.Deserialize<ActionData>(e.WebMessageAsJson);
                if(a.action=="ready"){
                    ReaderReady=true;bar.Hide();jump.Hide();view.Show();view.BringToFront();
                    RefreshReader(true);return;
                }
                if(!ReaderReady||shown!=thread()||a.revision!=revision)return;
                switch(a.action){
                case "drop":
                    dropped(e.AdditionalObjects.OfType<CoreWebView2File>().Select(f=>f.Path).ToArray());return;
                case "scroll":
                    readerTail=a.at;if(readerTail&&ReachedEnd!=null)ReachedEnd();return;
                case "external":
                    Uri url;
                    if(Uri.TryCreate(a.url,UriKind.Absolute,out url)&&(url.Scheme=="http"||url.Scheme=="https"))
                        Process.Start(new ProcessStartInfo(url.AbsoluteUri){UseShellExecute=true});
                    return;
                case "code":
                    Clipboard.SetText(a.text);Receipt(a.ticket,true,null);return;
                case "source":
                    if(a.taskId==null||!messages.Any(x=>x.TaskId==a.taskId))throw new InvalidOperationException();
                    string session=shown;
                    var data=await client.Call("source",new{session,taskId=a.taskId,location=a.location});
                    Receipt(a.ticket,session==shown&&data.lines!=null,new{data.start,data.line,data.total,data.lines});return;
                }
                if(a.index<0||a.index>=messages.Count)return;
                var m=messages[a.index];
                if(m.Id==null||m.Id!=a.id)return;
                switch(a.action){
                case "copy":Clipboard.SetText(m.Text);break;
                case "open":if(Open!=null)Open(m.Id,null);break;
                case "work":if(m.TaskId!=null&&Open!=null)Open(m.Id,m.TaskId);break;
                case "quote":if(Quote!=null)Quote(m.Id,m.Text);break;
                case "answer":
                    if(m.Choices!=null&&Answer!=null&&a.choice>=0&&a.choice<=m.Choices.Length)
                        Answer(m.Id,a.choice==m.Choices.Length?"":m.Choices[a.choice]);
                    break;
                }
            }catch(Exception){
                if(a!=null&&a.ticket>0)try{Receipt(a.ticket,false,null);}catch(Exception){}
            }
        }
    }
}
