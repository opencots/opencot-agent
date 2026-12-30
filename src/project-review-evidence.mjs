// SPDX-License-Identifier: MIT
// A whitelist of receipts for the isolated reviewer. No runner paths, test
// stdout, sessions, approval tokens or configuration are forwarded.
export function reviewEvidence(job){
  const {syntax,tests,required,blocked}=job.evidence
  const candidatePassed=['fixed','passed'].includes(tests)
  const ran=candidatePassed||['regression','baseline-failed'].includes(tests)
  return {
    scope:'selected source change only',
    sourceDigest:job.before.digest,candidateDigest:job.candidate.digest,
    syntax,required,blocked,tests,
    ...(ran?{docker:{suiteDigest:job.policy.runner?.sha256,
      basePassed:tests==='passed'||tests==='regression',candidatePassed}}:{}),
    files:job.entries?.length??1,dependencies:job.dependencies?.length??0,
    outsideThisCheck:['joint integration','serial loopback','physical hardware']
  }
}
