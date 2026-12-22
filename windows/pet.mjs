// SPDX-License-Identifier: MIT
import {runPet} from '../src/pet-bridge.mjs'
try{await runPet()}catch{process.stderr.write('无法加载桌宠设置。\n');process.exitCode=1}
