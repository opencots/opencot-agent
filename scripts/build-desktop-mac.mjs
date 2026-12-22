// SPDX-License-Identifier: MIT
import {execFileSync} from 'node:child_process'
import {createHash} from 'node:crypto'
import {mkdirSync,readFileSync,writeFileSync} from 'node:fs'
import {fileURLToPath} from 'node:url'

if(process.platform!=='darwin'||process.arch!=='arm64')throw Error('Requires macOS on Apple Silicon.')
const cwd=fileURLToPath(new URL('../',import.meta.url))
const source='portable/desktop-mac.m',output='runtime/opencot-desktop-mac'
mkdirSync(cwd+'runtime',{recursive:true})
execFileSync('/usr/bin/xcrun',['--sdk','macosx','clang','-O2','-Wall','-fobjc-arc','-mmacosx-version-min=15.0',
  '-framework','Cocoa','-framework','ApplicationServices','-framework','ScreenCaptureKit',
  '-framework','Carbon','-o',output,source],{cwd,stdio:'inherit'})
writeFileSync(cwd+'runtime/desktop-mac-sha',createHash('sha256').update(readFileSync(cwd+source)).digest('hex')+'\n')
