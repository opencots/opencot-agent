// SPDX-License-Identifier: MIT
// Extract only Microsoft's redistributable WinForms components. The browser
// runtime is supplied by Windows; there is no runtime downloader in the agent.
import {createHash} from 'node:crypto'
import {readFile,writeFile,copyFile} from 'node:fs/promises'
import {execFileSync} from 'node:child_process'
import {join,resolve} from 'node:path'

export async function webview(stageDir,destination,stage=async (path,name)=>copyFile(path,join(destination,name))){
  const version='1.0.3405.78'
  const url='https://api.nuget.org/v3-flatcontainer/microsoft.web.webview2/'+version+'/microsoft.web.webview2.'+version+'.nupkg'
  let sdk=process.env.OPENCOT_WEBVIEW2_SDK
  if(!sdk){
    sdk=join(stageDir,'webview.zip')
    const response=await fetch(url,{signal:AbortSignal.timeout(90000)})
    if(!response.ok)throw Error('WebView2 SDK download failed')
    await writeFile(sdk,new Uint8Array(await response.arrayBuffer()))
  }
  if(createHash('sha256').update(await readFile(sdk)).digest('hex')!=='d035807b2aaba871e8c014759626f566e96934e6ce6f0587056ee81d5228c373')
    throw Error('Unexpected WebView2 SDK. Use the official '+version+' NuGet package.')
  const names=['Microsoft.Web.WebView2.Core.dll','Microsoft.Web.WebView2.WinForms.dll']
  const files=[...names.map(n=>'lib/net462/'+n),'runtimes/win-x64/native/WebView2Loader.dll','LICENSE.txt','NOTICE.txt']
  execFileSync(join(process.env.SystemRoot,'System32','tar.exe'),['-xf',resolve(sdk),...files],{cwd:stageDir,windowsHide:true})
  for(const item of files)await stage(join(stageDir,item),item.endsWith('.txt')?'WebView2-'+item:item.split('/').pop())
  return names.map(n=>'/reference:'+join(destination,n))
}
