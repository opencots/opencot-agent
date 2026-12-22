// SPDX-License-Identifier: MIT
// Exercise the real WinForms classes and JSONL bridge in a hidden message
// loop. This fixture never calls Show(), changes the foreground window, uses
// the clipboard or issues system keyboard or mouse events.
using System;
using System.Diagnostics;
using System.Drawing;
using System.IO;
using System.Linq;
using System.Reflection;
using System.Text;
using System.Threading;
using System.Threading.Tasks;
using System.Windows.Forms;

namespace OpenCoT {
    internal static class Agent {
        internal static string Home;
        internal const string Title="OpenCoT Agent · 小秘书";
        internal const string InstanceName="小秘书";
        internal static string Node;
        internal static string Root;
        internal static void Show(string text){throw new Exception(text);}
        internal static ProcessStartInfo ProcessInfo(string command) {
            var info=new ProcessStartInfo(Node,command){
                UseShellExecute=false,CreateNoWindow=true,WorkingDirectory=Root,
                RedirectStandardOutput=true,RedirectStandardError=true,
                StandardOutputEncoding=Encoding.UTF8,StandardErrorEncoding=Encoding.UTF8
            };
            info.EnvironmentVariables["OPENCOT_AGENT_HOME"]=Home;
            return info;
        }
        static void Require(bool ok,string error){if(!ok)throw new Exception(error);}
        static object Call(PetChat chat,string name,params object[] args){
            return typeof(PetChat).GetMethod(name,BindingFlags.NonPublic|BindingFlags.Instance).Invoke(chat,args);
        }
        static T Field<T>(object target,string name){
            return (T)target.GetType().GetField(name,BindingFlags.NonPublic|BindingFlags.Instance).GetValue(target);
        }
        static async Task Wait(Func<bool> test){
            for(int i=0;i<300;i++) { if(test())return; await Task.Delay(50); }
            throw new TimeoutException("Pet fixture timed out.");
        }
        static void Snapshot(Control parent,Bitmap target,int x,int y){
            foreach(Control c in parent.Controls.Cast<Control>().Reverse()){
                if(c.Text.Contains("待审批事项")||c is VScrollBar)continue;
                var handle=c.Handle;
                c.DrawToBitmap(target,new Rectangle(x+c.Left,y+c.Top,c.Width,c.Height));
                Snapshot(c,target,x+c.Left,y+c.Top);
            }
        }
        static async Task Exercise() {
            // Check hand and foot placement in all five characters and the
            // offline pose. This also catches an outdated embedded atlas.
            using(var stream=typeof(PetArt).Assembly.GetManifestResourceStream("OpenCoT.Ants.png"))
            using(var atlas=new Bitmap(stream)){
                int[,] points={
                    {135,266,393,288,141,415,356,413,204,476,286,476},
                    {625,271,886,297,639,412,853,414,686,477,778,477},
                    {1123,271,1384,291,1135,419,1350,415,1194,476,1284,476},
                    {120,764,390,782,125,907,356,903,201,982,286,982},
                    {605,765,890,782,614,910,851,906,686,987,778,987},
                    {1132,762,1334,759,1110,912,1346,912,1182,988,1266,988}
                };
                for(int i=0;i<6;i++)for(int j=0;j<12;j+=2)
                    Require(atlas.GetPixel(points[i,j],points[i,j+1]).A>180,"limb "+i+"/"+j);
            }
            foreach(string id in PetArt.Ids){
                foreach(float scale in new[]{1f,1.5f,2f})using(var bmp=PetArt.Frame(scale,id,"测试","thinking",1.7,false,false,"新消息")){
                    Require(bmp.GetPixel(0,0).A==0,"transparency");
                    Require(bmp.GetPixel((int)(95*scale),(int)(108*scale)).A>250,"head");
                    Require(bmp.Width>=(int)(PetArt.Width*scale),"scale");
                }
            }
            using(var pet=new PetController(delegate{},delegate{})){
                pet.Start();
                await Wait(()=>pet.Profile!=null);
                Require(!pet.Visible,"disabled by default");
                Require(pet.Profile.session=="main","new home opens main");
                await pet.Save(new{session="pet",character="huazhi",x=20,y=15,notifications=false});
                Require(pet.Profile.character=="huazhi"&&pet.Profile.y==15&&!pet.Profile.notifications,"character");
                var bridge=Field<PetBridge>(pet,"bridge");
                var check=await bridge.Call("state",new {session="pet"});
                Require(check.state=="ready","daemon");
                using(var chat=new PetChat(pet,bridge,delegate{},delegate{})){
                    var hwnd=chat.Handle;
                    string packet=null;
                    pet.ContinueChat=payload=>packet=payload;
                    var draft=Field<TextBox>(chat,"draft");
                    var history=Field<PetConversation>(chat,"history");
                    var choices=Field<PetChoice>(chat,"models");
                    Func<bool> ready=()=>!Field<bool>(chat,"busy");
                    using(var reading=new PetConversation("test")){
                        reading.Size=new Size(400,230);
                        var rows=Enumerable.Range(1,32).Select(i=>new PetItem{id="m"+i,role="assistant",text="模拟消息 "+i}).ToArray();
                        using(var image=new Bitmap(400,230)){
                            reading.Sync(rows);reading.DrawToBitmap(image,reading.ClientRectangle);
                            var scroll=Field<VScrollBar>(reading,"bar");
                            scroll.Value=120;
                            reading.Sync(rows.Concat(new[]{new PetItem{id="new",role="assistant",text="新消息"}}).ToArray());
                            reading.DrawToBitmap(image,reading.ClientRectangle);
                            Require(scroll.Value==120&&!reading.AtEnd,"reader retains scroll anchor");
                            scroll.Value=Math.Max(0,scroll.Maximum-scroll.LargeChange+1);
                            reading.Sync(rows);reading.DrawToBitmap(image,reading.ClientRectangle);
                            Require(reading.AtEnd,"follow bottom");
                        }
                    }
                    chat.Status(check);
                    draft.Text="草稿待确认";
                    Call(chat,"Continue",true);
                    var text=Encoding.UTF8.GetString(Convert.FromBase64String(packet));
                    Require(text.Contains("草稿待确认")&&text.Contains("\"session\":\"pet\"")&&text.Contains("\"review\":true"),"private chat handoff");
                    Require(draft.Text=="草稿待确认","handoff does not consume draft");
                    draft.Clear();
                    Call(chat,"Reload");
                    await Wait(ready);
                    Require(choices.Count>=3,"models");
                    Call(chat,"SelectModel","sol");
                    await Wait(ready);
                    Require(choices.Text.Contains("sol"),"selected");
                    if(Environment.GetEnvironmentVariable("TEST_PET_SCREENSHOT")=="1") {
                        Call(chat,"Reload");
                        await Wait(ready);
                        using(var bmp=new Bitmap(chat.Width,chat.Height)){
                            chat.DrawToBitmap(bmp,new Rectangle(Point.Empty,bmp.Size));
                            Snapshot(chat,bmp,8,31);
                            bmp.Save(Path.Combine(Home,"pet-empty.png"),System.Drawing.Imaging.ImageFormat.Png);
                        }
                    }
                    draft.Text="今天做完了安装包，明天做回归测试。帮我整理一份简短的日报。";
                    Call(chat,"SendOrCancel");
                    await Wait(ready);
                    Require(history.MessageText.Contains("今日进展")&&history.MessageText.Contains("做完了安装包"),"text result");
                    if(Environment.GetEnvironmentVariable("TEST_PET_SCREENSHOT")=="1"){
                        using(var bmp=new Bitmap(chat.Width,chat.Height)){
                            chat.DrawToBitmap(bmp,new Rectangle(Point.Empty,bmp.Size));
                            Snapshot(chat,bmp,8,31);
                            bmp.Save(Path.Combine(Home,"pet-sample.png"),System.Drawing.Imaging.ImageFormat.Png);
                        }
                    }
                    Call(chat,"SelectSession","pet-two");
                    await Wait(ready);
                    Require(!history.MessageText.Contains("做完了安装包"),"session isolation");
                    var slow=bridge.Call("send",new {session="pet-two",prompt="slow-one",requestId="d1f724b767c4459c84f89d7428ddb6d1"});
                    var concurrent=await bridge.Call("state",new {session="pet-two"});
                    Require(concurrent.state=="ready"&&(await slow).reply=="alpha","multiplex");
                    Call(chat,"SelectSession","pet");
                    await Wait(ready);
                    Require(history.MessageText.Contains("做完了安装包")&&!history.MessageText.Contains("slow-one"),"history");
                    draft.Text="hold-this-turn";
                    Call(chat,"SendOrCancel");
                    await Wait(()=>File.Exists(Path.Combine(Home,"pet-prompt-started")));
                    Require(!ready(),"turn already completed before cancellation");
                    Call(chat,"SendOrCancel");
                    await Wait(ready);
                    Require(Field<string>(chat,"requestId")==null,"in-progress request left behind");
                    var job=bridge.Call("send",new {session="pet-two",prompt="test-owner-win",execute=true,requestId=Guid.NewGuid().ToString("N")});
                    PetData state=null;
                    for(int i=0;i<100;i++){
                        state=await bridge.Call("state",new {session="pet"});
                        if(state.ownerPending>0)break;
                        await Task.Delay(60);
                    }
                    chat.Status(state);
                    Require(state.ownerPending==1&&Field<Button>(chat,"review").Text.Contains("在这里核对"),"owner prompt");
                    var item=(await bridge.Call("reviews")).items.Single();
                    Require(item.session=="pet-two","origin session");
                    var details=await bridge.Call("inspect",new {session=item.session,reviewId=item.id});
                    Require(details.recoverable&&details.text.Contains("checked.md"),"full review");
                    var approval=await bridge.Call("decide",new {session=item.session,reviewId=item.id,decision="approve"});
                    Require(approval.reply.Contains("已允许"),"approval");
                    await job;
                    Require((await bridge.Call("reviews")).items.Length==0,"owner request cleared");
                    Require(!chat.Visible&&!pet.Visible,"unexpected interactive window");
                    Require((await bridge.Config()).session=="pet","session persisted");
                }
            }
        }
        [STAThread]
        public static int Main(string[] args) {
            Console.OutputEncoding=new UTF8Encoding(false);
            Home=args[0]; Node=args[1]; Root=args[2];
            if(!File.Exists(Path.Combine(Home,"pet-fixture-marker")))return 2;
            Application.EnableVisualStyles();
            Application.SetCompatibleTextRenderingDefault(false);
            Application.SetUnhandledExceptionMode(UnhandledExceptionMode.ThrowException);
            int code=1;
            using(var context=new WindowsFormsSynchronizationContext()){
                SynchronizationContext.SetSynchronizationContext(context);
                context.Post(async ignored=>{
                    try {await Exercise();code=0;}
                    catch(Exception err){Console.Error.WriteLine(err);}
                    finally{Application.ExitThread();}
                },null);
                Application.Run();
            }
            return code;
        }
    }
}
