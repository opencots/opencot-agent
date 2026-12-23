// SPDX-License-Identifier: MIT
using System;
using System.Collections.Generic;
using System.Drawing;
using System.Drawing.Imaging;
using System.IO;
using System.Linq;
using System.Text;
using System.Text.RegularExpressions;
using System.Windows.Forms;

namespace OpenCoT {
    // Keep only a bounded copy of the selected bytes. No paths go to the bridge.
    internal sealed class PetFile {
        internal readonly string Name,Type,Text;
        internal readonly bool Compressed;
        internal string PreviewPath {get;private set;}
        internal string Kind {get{return Type.StartsWith("application/")?"document":Type.Split('/')[0];}}
        internal bool Playable {get{return Kind=="audio"||Kind=="video";}}
        static readonly Dictionary<string,string> Formats=new Dictionary<string,string>{
            {"pdf","application/pdf"},
            {"doc","application/msword"},
            {"docx","application/vnd.openxmlformats-officedocument.wordprocessingml.document"},
            {"xls","application/vnd.ms-excel"},
            {"xlsx","application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"},
            {"ppt","application/vnd.ms-powerpoint"},
            {"pptx","application/vnd.openxmlformats-officedocument.presentationml.presentation"},
            {"mp4","video/mp4"},
            {"wav","audio/wav"},
            {"mp3","audio/mpeg"},
            {"m4a","audio/mp4"},
            {"ogg","audio/ogg"},
        };
        internal static string Extensions {get{return String.Join(";",Formats.Keys.Select(k=>"*."+k));}}
        static void CheckFormat(string name,byte[] bytes){
            string ext=Path.GetExtension(name).ToLowerInvariant();
            string h=Encoding.ASCII.GetString(bytes,0,Math.Min(bytes.Length,16));
            bool ok=false;
            switch(ext){
                case ".pdf":ok=h.StartsWith("%PDF-");break;
                case ".docx":case ".xlsx":case ".pptx":ok=h.StartsWith("PK\x03\x04",StringComparison.Ordinal);break;
                case ".doc":case ".ppt":case ".xls":ok=bytes.Take(8).SequenceEqual(new byte[]{208,207,17,224,161,177,26,225});break;
                case ".mp4":case ".m4a":ok=h.Length>=12&&h.Substring(4,4)=="ftyp";break;
                case ".wav":ok=h.StartsWith("RIFF")&&h.Length>=12&&h.Substring(8,4)=="WAVE";break;
                case ".mp3":ok=h.StartsWith("ID3")||bytes.Length>=2&&bytes[0]==255&&(bytes[1]&224)==224;break;
                case ".ogg":ok=h.StartsWith("OggS");break;
            }
            if(!ok)throw new InvalidDataException("文件内容和扩展名不符。");
        }
        internal readonly byte[] Bytes;
        internal bool IsImage {get{return Type.StartsWith("image/",StringComparison.Ordinal);}}
        internal const string TextTypes="txt md markdown csv tsv json jsonl log yaml yml xml toml ini sql js jsx ts tsx mjs cjs py rs go java kt cs c h cpp hpp rb php css html sh ps1 bat vue swift r";
        static readonly UTF8Encoding Utf8=new UTF8Encoding(false,true);
        static string Mime(string name){
            if(name.Length>120||Regex.IsMatch(name,@"[\\/:*?""<>|\x00-\x1f\u202a-\u202e\u2066-\u2069]"))
                throw new InvalidDataException("请缩短或修改文件名。");
            var ext=Path.GetExtension(name).TrimStart('.').ToLowerInvariant();
            if(Formats.ContainsKey(ext))return Formats[ext];
            if(ext=="jpg"||ext=="jpeg")return "image/jpeg";
            if(ext=="png"||ext=="webp")return "image/"+ext;
            if(ext=="md"||ext=="markdown")return "text/markdown";
            if(TextTypes.Split(' ').Contains(ext))return "text/plain";
            throw new InvalidDataException("不支持此格式，请查看附件选择器。");
        }
        static void CheckSize(string type,long size){
            if(size<=0)throw new InvalidDataException("不能添加空文件。");
            if(Formats.ContainsValue(type)){
                if(size>10485760)throw new InvalidDataException("单次附件上限为 10 MiB。");
                return;
            }
            if(type.StartsWith("text/",StringComparison.Ordinal)){
                if(size>32768)throw new InvalidDataException("文本合计不能超过 32 KiB。");
            }else if(size>8388608||type=="image/webp"&&size>1048576)
                throw new InvalidDataException(type=="image/webp"?"WebP 最大 1 MiB。":"图片超过 8 MiB，请先压缩。");
        }
        internal static PetFile Load(string path){
            if(String.IsNullOrEmpty(path)||!Regex.IsMatch(path,@"^[A-Za-z]:[\\/]")||path.IndexOf(':',2)>=0)
                throw new InvalidDataException("请选择本机上的普通文件。");
            var info=new FileInfo(path);
            if((info.Attributes&(FileAttributes.Directory|FileAttributes.ReparsePoint|FileAttributes.Device))!=0)
                throw new InvalidDataException("不能添加文件夹或链接。");
            var type=Mime(info.Name);
            using(var stream=new FileStream(path,FileMode.Open,FileAccess.Read,FileShare.Read)){
                var length=stream.Length;
                CheckSize(type,length);
                var bytes=new BinaryReader(stream).ReadBytes((int)length);
                if(bytes.Length!=length)throw new InvalidDataException("文件已变化，请重新添加。");
                var file=new PetFile(info.Name,bytes);
                if(file.Playable)file.PreviewPath=info.FullName;
                return file;
            }
        }
        internal PetFile(string name,byte[] bytes,bool compressed=false){
            Compressed=compressed;
            Name=name;Bytes=bytes;Type=Mime(name);
            CheckSize(Type,bytes.Length);
            if(Formats.ContainsValue(Type))CheckFormat(Name,Bytes);
            else if(!IsImage){
                try{Text=Utf8.GetString(bytes).TrimStart('\ufeff');}
                catch(DecoderFallbackException){throw new InvalidDataException("请选择 UTF-8 编码的文本。");}
                if(String.IsNullOrWhiteSpace(Text)||Text.IndexOf('\0')>=0)throw new InvalidDataException("文件为空或包含二进制数据。");
            }else if(Type=="image/webp"){
                if(bytes.Length<20||Encoding.ASCII.GetString(bytes,0,4)!="RIFF"||Encoding.ASCII.GetString(bytes,8,4)!="WEBP")
                    throw new InvalidDataException("WebP 文件格式不符。");
            }else using(var image=BitmapCopy()){
                if(bytes.Length>1048576){
                    var smaller=Shrink(image,Name);
                    Bytes=smaller.Bytes;Name=smaller.Name;Type=smaller.Type;Compressed=true;
                }
            }
        }
        internal static void CheckPixels(Image image){
            if((long)image.Width*image.Height>24000000)throw new InvalidDataException("图片尺寸过大，请先裁剪。");
        }
        internal Bitmap BitmapCopy(){
            using(var source=new MemoryStream(Bytes))
            using(var image=Image.FromStream(source,false,true)){
                if(image.RawFormat.Guid!=(Type=="image/png"?ImageFormat.Png.Guid:ImageFormat.Jpeg.Guid))
                    throw new InvalidDataException("图片格式与扩展名不一致。");
                CheckPixels(image);
                return new Bitmap(image);
            }
        }
        static PetFile Shrink(Image image,string original){
            string name=Path.GetFileNameWithoutExtension(original)+".jpg";
            if(name.Length>120)name="压缩图片.jpg";
            double k=Math.Min(1,2048.0/Math.Max(image.Width,image.Height));
            using(var canvas=new Bitmap(Math.Max(1,(int)(image.Width*k)),Math.Max(1,(int)(image.Height*k)))){
                using(var g=Graphics.FromImage(canvas)){
                    g.Clear(Color.White);
                    g.InterpolationMode=System.Drawing.Drawing2D.InterpolationMode.HighQualityBicubic;
                    g.DrawImage(image,0,0,canvas.Width,canvas.Height);
                }
                return Encode(canvas,name);
            }
        }
        internal static PetFile Screenshot(Image image){
            CheckPixels(image);
            using(var bytes=new MemoryStream()){
                image.Save(bytes,ImageFormat.Png);
                if(bytes.Length>8388608)return Shrink(image,"截图-压缩.png");
                return new PetFile("截图.png",bytes.ToArray());
            }
        }
        internal static void Validate(List<PetFile> batch){
            if(batch.Count>6)throw new InvalidDataException("每次最多添加 6 个附件。");
            if(batch.Count(f=>f.Kind=="video")>1)throw new InvalidDataException("每次只可添加一段 MP4 视频。");
            if(batch.Where(f=>f.Kind!="text").Sum(f=>f.Bytes.Length)>10485760)throw new InvalidDataException("附件合计不能超过 10 MiB。");
            if(batch.Where(f=>f.Kind=="text").Sum(f=>f.Bytes.Length)>32768)throw new InvalidDataException("文本合计不能超过 32 KiB。");
            if(batch.Count(f=>f.IsImage)>1&&batch.Any(f=>f.Type=="image/webp"))
                throw new InvalidDataException("WebP 请单张发送，或在网页合并。");
        }
        static PetFile Merge(PetFile[] pictures){
            using(var canvas=new Bitmap(1920,720*((pictures.Length+1)/2))){
                using(var g=Graphics.FromImage(canvas)){
                    g.Clear(Color.White);
                    g.InterpolationMode=System.Drawing.Drawing2D.InterpolationMode.HighQualityBicubic;
                    for(int i=0;i<pictures.Length;i++)using(var image=pictures[i].BitmapCopy()){
                        double k=Math.Min(1,Math.Min(960.0/image.Width,720.0/image.Height));
                        g.DrawImage(image,(i%2)*960,(i/2)*720,Math.Max(1,(int)(image.Width*k)),Math.Max(1,(int)(image.Height*k)));
                    }
                }
                return Encode(canvas,"合并图片-"+pictures.Length+".jpg");
            }
        }
        static PetFile Encode(Image canvas,string name){
            var codec=ImageCodecInfo.GetImageEncoders().First(c=>c.FormatID==ImageFormat.Jpeg.Guid);
            foreach(long q in new long[]{92,76,55,36})
            using(var bytes=new MemoryStream())
            using(var options=new EncoderParameters(1)){
                options.Param[0]=new EncoderParameter(System.Drawing.Imaging.Encoder.Quality,q);
                canvas.Save(bytes,codec,options);
                if(bytes.Length<=1048576)return new PetFile(name,bytes.ToArray(),true);
            }
            throw new InvalidDataException("图片过大，请裁剪或分批发送。");
        }
        internal static object[] Pack(List<PetFile> batch){
            Validate(batch);
            if(batch.Count==0)return null;
            var files=batch.Where(f=>!f.IsImage).ToList();
            var pictures=batch.Where(f=>f.IsImage).ToArray();
            if(pictures.Length>0)files.Add(pictures.Length==1?pictures[0]:Merge(pictures));
            return files.Select(f=>(object)new {name=f.Name,type=f.Type,data=Convert.ToBase64String(f.Bytes)}).ToArray();
        }
        public override string ToString(){return Name+(Compressed?"（已压缩）":"")+"  ·  "+(Bytes.Length/1024.0).ToString("0.0")+" KiB";}
    }

    internal sealed partial class PetChat {
        readonly Dictionary<string,List<PetFile>> fileDrafts=new Dictionary<string,List<PetFile>>();
        List<PetFile> files=new List<PetFile>();
        readonly Button suggest=Btn("切换模型"),attach=Btn("附件"),paste=Btn("粘贴"), inspectFiles=Btn(""), removeFile=Btn("×");
        bool HasFiles {get{return files.Count!=0;}}
        bool CanAttach {get{return !disposed&&!busy&&!peerBusy&&!execute.Checked;}}
        const string FilePrompt="请阅读并概括所附文件的主要内容。";
        static bool HasFilesIn(IDataObject data){
            return data!=null&&(data.GetDataPresent(DataFormats.FileDrop,false)||data.GetDataPresent(DataFormats.Bitmap,true));
        }
        void FileError(Exception e){
            Note(e is InvalidDataException?e.Message:"无法读取附件，请检查文件和格式。",true);
        }
        void AddFiles(IEnumerable<PetFile> incoming){
            if(!CanAttach){Note(execute.Checked?"请先关闭「本次执行任务」。":"会话正忙，请稍后再添加。",true);return;}
            var batch=files.Concat(incoming.Take(7-files.Count)).ToList();
            if(batch.Count==files.Count)throw new InvalidDataException("没有可读取的文件。");
            PetFile.Validate(batch);
            files=batch;
            ContextBar();
            if(NeedsModel())Note(Compatible()==null?"暂无支持此附件的模型。":"需要切换模型，附件会保留。",true);
            else Note("已添加 "+files.Count+" 个附件，点击文件名预览。");
            draft.Focus();
        }
        bool AcceptData(IDataObject data){
            try{
                if(!HasFilesIn(data))return false;
                if(data.GetDataPresent(DataFormats.FileDrop,false)){
                    var paths=data.GetData(DataFormats.FileDrop,false) as string[];
                    if(paths==null||paths.Length==0)throw new InvalidDataException("请重新选择本机文件。");
                    if(paths.Length+files.Count>6)throw new InvalidDataException("每次最多添加 6 个附件。");
                    AddFiles(paths.Select(PetFile.Load));
                }else{
                    using(var image=data.GetData(DataFormats.Bitmap,true) as Image){
                        if(image==null)throw new InvalidDataException("无法读取剪贴板图片。");
                        AddFiles(new[]{PetFile.Screenshot(image)});
                    }
                }
            }catch(Exception e){FileError(e);}
            return true;
        }
        internal Func<IDataObject> ReadClipboard=Clipboard.GetDataObject;
        bool PasteFiles(){
            try{return AcceptData(ReadClipboard());}
            catch{Note("剪贴板繁忙，请重试。",true);return true;}
        }
        void PickFiles(){
            using(var dialog=new OpenFileDialog {Multiselect=true,CheckFileExists=true,DereferenceLinks=false,RestoreDirectory=true,
                Title="添加附件 · 最多 6 个",Filter="文档、图片、视频、录音和代码|"+PetFile.Extensions+";*."+PetFile.TextTypes.Replace(" ",";*.")+";*.png;*.jpg;*.jpeg;*.webp|所有文件|*.*"}){
                if(dialog.ShowDialog(this)!=DialogResult.OK)return;
                try{AddFiles(dialog.FileNames.Select(PetFile.Load));}catch(Exception e){FileError(e);}
            }
        }
        void RemoveAt(int index){
            if(busy||index<0||index>=files.Count)return;
            files.RemoveAt(index);ContextBar();Note("已移除附件。");
        }
        void AttachHandlers(){
            suggest.Visible=inspectFiles.Visible=removeFile.Visible=false;
            suggest.Click+=(s,e)=>SupportsFiles();
            paste.AccessibleName="粘贴文字或文件";
            paste.Click+=(s,e)=>{draft.Focus();if(!PasteFiles())draft.Paste();};
            attach.AccessibleName="添加附件";
            removeFile.AccessibleName="移除最后一个附件";
            attach.Click+=(s,e)=>PickFiles();
            removeFile.Click+=(s,e)=>RemoveAt(files.Count-1);
            inspectFiles.Click+=(s,e)=>ReviewFiles(false);
            draft.PasteFiles=PasteFiles;
            var menu=new ContextMenuStrip();
            var undo=menu.Items.Add("撤销",null,(s,e)=>draft.Undo());
            var cut=menu.Items.Add("剪切",null,(s,e)=>draft.Cut());
            var copy=menu.Items.Add("复制",null,(s,e)=>draft.Copy());
            menu.Items.Add("粘贴文字或文件",null,(s,e)=>{if(!PasteFiles())draft.Paste();});
            menu.Items.Add("全选",null,(s,e)=>draft.SelectAll());
            menu.Opening+=(s,e)=>{undo.Enabled=draft.CanUndo;cut.Enabled=copy.Enabled=draft.SelectionLength>0;};
            draft.ContextMenuStrip=menu;
            draft.Disposed+=(s,e)=>menu.Dispose();
            foreach(var area in new Control[]{this,composer,body,history,draft,placeholder,head}){
                area.AllowDrop=true;
                DragEventHandler drag=(s,e)=>{
                    bool possible=HasFilesIn(e.Data)&&(e.AllowedEffect&DragDropEffects.Copy)!=0;
                    e.Effect=possible&&CanAttach?DragDropEffects.Copy:DragDropEffects.None;
                    if(possible)Note(CanAttach?"松开以添加附件，确认后发送。":execute.Checked?"请先关闭「本次执行任务」。":"会话正忙，请稍后再添加。",!CanAttach);
                };
                area.DragEnter+=drag;
                area.DragOver+=drag;
                area.DragLeave+=(s,e)=>{if(CanAttach)Note("Enter 发送 · Shift + Enter 换行");};
                area.DragDrop+=(s,e)=>{
                    e.Effect=DragDropEffects.None;
                    if((e.AllowedEffect&DragDropEffects.Copy)!=0&&AcceptData(e.Data)&&CanAttach)e.Effect=DragDropEffects.Copy;
                };
            }
        }
        // Use the local media stack only on explicit preview. Do not create
        // temporary copies or send filesystem paths to Node or the provider.
        void PreviewRecording(Form parent,PetFile file){
            if(file==null||!file.Playable||file.PreviewPath==null)return;
            using(var source=new FileStream(file.PreviewPath,FileMode.Open,FileAccess.Read,FileShare.Read)){
                if(source.Length!=file.Bytes.Length||!new BinaryReader(source).ReadBytes(file.Bytes.Length).SequenceEqual(file.Bytes)){
                    MessageBox.Show(parent,"原文件已变化，请重新添加后预览。");return;
                }
                using(var preview=new Form{Text=file.Name,Font=regular,ShowIcon=false,StartPosition=FormStartPosition.CenterParent,
                    ClientSize=new Size(Px(550),Px(file.Kind=="video"?355:135))}){
                    var media=new System.Windows.Controls.MediaElement{
                        LoadedBehavior=System.Windows.Controls.MediaState.Manual,
                        UnloadedBehavior=System.Windows.Controls.MediaState.Close,
                        Stretch=System.Windows.Media.Stretch.Uniform
                    };
                    var host=new System.Windows.Forms.Integration.ElementHost{Dock=DockStyle.Fill,Child=media};
                    var play=Btn("播放",true);play.Dock=DockStyle.Bottom;play.Height=Px(36);
                    var status=new Label{Dock=DockStyle.Bottom,Height=Px(30),Text="读取本机媒体…",TextAlign=ContentAlignment.MiddleCenter};
                    preview.Controls.Add(host);preview.Controls.Add(status);preview.Controls.Add(play);
                    bool playing=false;
                    play.Enabled=false;
                    media.MediaOpened+=(s,e)=>{
                        play.Enabled=true;
                        status.Text=media.NaturalDuration.HasTimeSpan?"时长 "+media.NaturalDuration.TimeSpan.ToString("hh\\:mm\\:ss"):file.Name;
                    };
                    media.MediaFailed+=(s,e)=>{status.Text="系统无法解码此媒体。";play.Enabled=false;};
                    media.MediaEnded+=(s,e)=>{media.Stop();play.Text="重播";playing=false;};
                    play.Click+=(s,e)=>{
                        if(playing){media.Pause();play.Text="继续";}
                        else{media.Play();play.Text="暂停";}
                        playing=!playing;
                    };
                    preview.Shown+=(s,e)=>{media.Source=new Uri(file.PreviewPath);media.Pause();};
                    preview.FormClosing+=(s,e)=>media.Close();
                    preview.ShowDialog(parent);
                }
            }
        }
        PetData catalog;
        bool Accepts(string[] inputs){
            return files.All(f=>f.Kind=="text"||inputs!=null&&inputs.Contains(f.Kind));
        }
        bool NeedsModel(){return HasFiles&&catalog!=null&&!Accepts(catalog.inputs);}
        PetItem Compatible(){
            return (catalog.items??new PetItem[0]).Where(m=>Accepts(m.inputs))
                .OrderByDescending(m=>m.kind=="account"&&m.model=="gpt-6.3-astra").FirstOrDefault();
        }
        bool SupportsFiles(){
            if(!HasFiles)return true;
            if(catalog==null||String.IsNullOrEmpty(catalog.current)){Note("请先核对当前模型。",true);return false;}
            if(!NeedsModel())return true;
            var choice=Compatible();
            if(choice==null){
                Note("没有支持此附件的模型，请检查账号。",true);return false;
            }
            if(MessageBox.Show(this,"当前模型不支持这些附件。仅将本会话切换到 "+choice.model+"？文件会保留，切换后请再次点发送。",Text,
                MessageBoxButtons.YesNo,MessageBoxIcon.Question,MessageBoxDefaultButton.Button2)==DialogResult.Yes)
                SelectModel(choice.name);
            return false;
        }
        bool ReviewFiles(bool sending){
            if(!HasFiles)return false;
            using(var view=new Form{Text=(sending?"确认发送附件":"查看附件")+" · "+Agent.InstanceName,Font=regular,ShowIcon=false,
                AutoScaleMode=AutoScaleMode.None,BackColor=Color.White,StartPosition=FormStartPosition.CenterParent,
                ClientSize=new Size(Px(460),Px(412)),FormBorderStyle=FormBorderStyle.FixedDialog,MaximizeBox=false,MinimizeBox=false}){
                var list=new ListBox{AccessibleName="待发送附件",IntegralHeight=false,HorizontalScrollbar=true};
                var picture=new PictureBox{SizeMode=PictureBoxSizeMode.Zoom,BackColor=surface};
                var text=new TextBox{ReadOnly=true,Multiline=true,ScrollBars=ScrollBars.Vertical,BackColor=surface,BorderStyle=BorderStyle.None};
                var play=Btn("预览播放");
                play.SetBounds(Px(14),Px(239),Px(110),Px(34));
                var note=new Label{ForeColor=ink,UseMnemonic=false,AutoEllipsis=true,Font=small};
                var ok=Btn(sending?"确认发送":"完成",true);
                var remove=Btn("移除选中项");
                var cancel=Btn("返回");
                list.SetBounds(Px(14),Px(14),Px(432),Px(92));
                text.SetBounds(Px(14),Px(116),Px(432),Px(162));picture.Bounds=text.Bounds;
                note.SetBounds(Px(14),Px(285),Px(432),Px(76));
                remove.SetBounds(Px(14),Px(365),Px(116),Px(34));
                cancel.SetBounds(Px(238),Px(365),Px(84),Px(34));
                ok.SetBounds(Px(330),Px(365),Px(116),Px(34));
                ok.DialogResult=DialogResult.OK;cancel.DialogResult=DialogResult.Cancel;
                view.CancelButton=cancel;
                view.Controls.AddRange(new Control[]{list,text,picture,note,remove,cancel,ok,play});
                play.BringToFront();
                play.Click+=(s,e)=>{
                    try{PreviewRecording(view,list.SelectedItem as PetFile);}
                    catch{MessageBox.Show(view,"无法播放，请检查文件是否已移动或系统是否支持该编码。");}
                };
                Action update=()=>{
                    note.Text=(sending?"发给 "+models.Text+"，内容可能保留在会话、备份和模型提供方。":"附件只保留在当前窗口的草稿中。")+
                        (files.Any(f=>f.Kind=="video")&&sending?" 开发站会提取视频画面和音轨供模型分析，最多 120 秒、12 帧，可能遗漏细节。":"")+
                        (files.Count(f=>f.IsImage)>1?" 多张图片将按顺序合并。":"")+
                        (sending&&String.IsNullOrWhiteSpace(draft.Text)?"\r\n未填写消息，将使用「"+FilePrompt+"」":"");
                };
                list.SelectedIndexChanged+=(s,e)=>{
                    if(picture.Image!=null){picture.Image.Dispose();picture.Image=null;}
                    var f=list.SelectedItem as PetFile;
                    if(f==null)return;
                    play.Visible=f.Playable;
                    bool show=f.IsImage&&f.Type!="image/webp";
                    text.Visible=!show;picture.Visible=show;
                    if(show)picture.Image=f.BitmapCopy();
                    else if(f.Playable)text.Text=f.Name+"\r\n点击「预览播放」在本机核对录音或视频。";
                    else if(f.Kind=="document")text.Text=f.Name+"\r\n文档将在确认后交给模型服务读取。";
                    else text.Text=f.Text==null?"WebP · 当前小窗不支持预览。":f.Text.Replace("\r\n","\n").Replace("\n","\r\n");
                };
                remove.Click+=(s,e)=>{
                    int i=list.SelectedIndex;
                    if(i<0)return;
                    RemoveAt(i);list.Items.RemoveAt(i);update();
                    if(!HasFiles)view.DialogResult=DialogResult.Cancel;
                    else list.SelectedIndex=Math.Min(i,files.Count-1);
                };
                list.Items.AddRange(files.ToArray());list.SelectedIndex=0;
                update();
                try{return view.ShowDialog(this)==DialogResult.OK&&HasFiles;}
                finally{if(picture.Image!=null)picture.Image.Dispose();}
            }
        }
    }
}
