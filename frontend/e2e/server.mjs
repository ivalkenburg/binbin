import { spawn, execFileSync } from 'node:child_process'
import { mkdtempSync, rmSync } from 'node:fs'
import { createServer, request } from 'node:http'
import { tmpdir } from 'node:os'
import { resolve } from 'node:path'
import { createInterface } from 'node:readline'

const origin = new URL(process.env.BINBIN_E2E_URL ?? 'http://127.0.0.1:4175')
const buildOutput = execFileSync('cargo', [
  'build', '--locked', '--manifest-path', '../backend/Cargo.toml', '--bin', 'binbin',
  '--message-format=json-render-diagnostics',
], { encoding: 'utf8', stdio: ['ignore', 'pipe', 'inherit'] })
const binary = buildOutput.trim().split('\n').map((line) => JSON.parse(line)).find((message) =>
  message.reason === 'compiler-artifact' && message.target.name === 'binbin' && message.executable,
)
if (!binary) throw new Error('Cargo did not report a Binbin executable.')
const backend = binary.executable
const dir = mkdtempSync(resolve(tmpdir(), 'binbin-e2e-'))
let child

function cleanup() {
  child?.kill()
  rmSync(dir, { recursive: true, force: true })
}
process.on('exit', cleanup)
process.on('SIGINT', () => process.exit())
process.on('SIGTERM', () => process.exit())

const env = {
  ...process.env,
  BINBIN_DATA_DIR: dir,
  BINBIN_BIND: '127.0.0.1:0',
  BINBIN_PUBLIC_URL: origin.href,
  BINBIN_STATIC_DIR: resolve('dist'),
  BINBIN_LOG_FORMAT: 'json',
  RUST_LOG: 'binbin=info',
}
for (const name of ['alice', 'bob', 'carol', 'pagination-focus', 'pagination-loading', 'pagination-sort']) {
  execFileSync(backend, ['user', 'add', name, '--password-stdin'], { env, input: 'playwright-password\n' })
}
child = spawn(backend, ['serve'], { env, stdio: ['ignore', 'pipe', 'inherit'] })
child.on('exit', (code) => process.exit(code ?? 1))
let upstreamPort
let fault = ''
let blockStatus = false
createInterface({ input: child.stdout }).on('line', (line) => {
  const entry = JSON.parse(line)
  if (entry.event !== 'server.start') return
  const address = /^127\.0\.0\.1:(\d+)$/.exec(entry.address)
  if (address) upstreamPort = Number(address[1])
})

const server = createServer((incoming, outgoing) => {
  const path = new URL(incoming.url, origin)
  if (path.pathname === '/__test/next-upload' && incoming.method === 'POST') {
    fault = path.searchParams.get('fault') ?? ''
    outgoing.writeHead(204).end()
    return
  }
  if (!upstreamPort) {
    outgoing.writeHead(503).end()
    return
  }
  const action = path.pathname === '/api/shares/files' && incoming.method === 'POST' ? fault : ''
  if (action) fault = ''
  if (blockStatus && path.pathname.startsWith('/api/uploads/')) {
    blockStatus = false
    outgoing.writeHead(503, { 'Content-Type': 'application/json' }).end(JSON.stringify({
      code: 'storage_unavailable', message: 'Status temporarily unavailable.', retryable: true,
    }))
    return
  }
  const upstream = request({
    hostname: '127.0.0.1', port: upstreamPort, path: incoming.url,
    method: incoming.method, headers: incoming.headers,
  }, (response) => {
    const send = () => {
      if (outgoing.destroyed) {
        response.destroy()
        return
      }
      outgoing.writeHead(response.statusCode, response.headers)
      response.pipe(outgoing)
    }
    if (action === 'lose' && response.statusCode === 201) {
      response.resume()
      response.on('end', () => {
        blockStatus = true
        outgoing.writeHead(201, { 'Content-Type': 'application/json', 'Content-Length': 100 })
        outgoing.write('{')
        setTimeout(() => outgoing.destroy(), 100)
      })
    } else if (action === 'delay') {
      setTimeout(send, 1600)
    } else {
      send()
    }
  })
  incoming.on('aborted', () => upstream.destroy())
  outgoing.on('close', () => { if (!outgoing.writableFinished) upstream.destroy() })
  upstream.on('error', () => {
    if (!outgoing.destroyed) outgoing.writeHead(502).end()
  })
  incoming.pipe(upstream)
})
server.listen(Number(origin.port), origin.hostname)
