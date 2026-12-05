import { execFileSync } from 'node:child_process'
import { mkdir, readFile, writeFile } from 'node:fs/promises'
import { join } from 'node:path'
import { expect, test, type Page, type Response, type TestInfo } from '@playwright/test'
import type { OwnedShare } from '../src/lib/shares'

async function signIn(page: Page, name = 'alice') {
  await page.goto('/')
  await expect(page.getByRole('heading', { name: 'Sign in' })).toBeVisible()
  await expect(page.getByRole('banner')).toHaveCount(0)
  const username = page.getByLabel('Username')
  await expect(username).toBeFocused()
  const centered = await page.getByRole('form', { name: 'Sign in' }).evaluate((card) => {
    const { x, y, width, height } = card.getBoundingClientRect()
    return Math.abs(x + width / 2 - window.innerWidth / 2) <= 1
      && Math.abs(y + height / 2 - window.innerHeight / 2) <= 1
  })
  expect(centered).toBe(true)
  await username.fill(name)
  await page.getByLabel('Password').fill('playwright-password')
  await page.getByRole('button', { name: 'Sign in' }).click()
  await expect(page.getByRole('heading', { name: 'New share' })).toBeVisible()
}

async function shareLink(page: Page) {
  const ready = page.getByRole('heading', { name: 'Your link is ready' })
  await expect(ready).toBeFocused()
  return page.getByRole('textbox', { name: 'Share link' }).inputValue()
}

async function holdResponse(page: Page, match: string | ((url: URL) => boolean), whilePending: () => Promise<void>) {
  let release!: () => void
  const allowed = new Promise<void>((resolve) => { release = resolve })
  await page.route(match, async (route) => {
    await allowed
    await route.continue()
  }, { times: 1 })
  try {
    await whilePending()
  } finally {
    release()
  }
}

test('sign in, create and copy a paste, isolate owners, and revoke its public link', async ({ page, browser, context }) => {
  await signIn(page)
  const ownerBar = await page.locator('.topbar').evaluate((bar) => getComputedStyle(bar).backgroundColor)
  await page.getByRole('tab', { name: 'Upload files' }).focus()
  await page.keyboard.press('ArrowRight')
  await expect(page.getByRole('tab', { name: 'Paste text' })).toHaveAttribute('aria-selected', 'true')
  const cyrillic = 'Ѣ'
  await page.getByLabel('Text or code').fill(`first line ${cyrillic}\n<script>window.pasteRan = true</script>`)
  await page.getByLabel('Share name (optional)').fill('Browser paste')
  await page.getByRole('button', { name: 'Create link' }).click()
  const url = await shareLink(page)
  await context.grantPermissions(['clipboard-read', 'clipboard-write'])
  await page.getByRole('button', { name: 'Copy link', exact: true }).click()
  await expect(page.getByRole('button', { name: 'Copied' })).toBeVisible()
  await expect.poll(() => page.evaluate(() => navigator.clipboard.readText())).toBe(url)
  await expect(page.getByRole('link', { name: 'Browser paste' })).toBeVisible()

  const recipient = await browser.newContext()
  try {
    expect(await recipient.cookies()).toHaveLength(0)
    const reader = await recipient.newPage()
    const openingShare = reader.getByRole('status').filter({ hasText: 'Opening share…' })
    const publicRequest = '**/api/public/shares/*'
    await holdResponse(reader, publicRequest, async () => {
      await reader.goto(url)
      await expect(openingShare).toHaveCSS('opacity', '1')
      await expect(reader.getByRole('banner')).toBeVisible()
    })
    await expect(reader.getByRole('heading', { name: 'Browser paste' })).toBeVisible()
    await expect(reader.getByLabel('Paste contents')).toContainText('<script>window.pasteRan = true</script>')
    const loadedFonts = await reader.evaluate(async (text) => {
      const fonts = await document.fonts.load('13px "JetBrains Mono Variable"', text)
      return fonts.length
    }, cyrillic)
    expect(loadedFonts).toBeGreaterThan(0)
    expect(await reader.evaluate(() => Object.hasOwn(window, 'pasteRan'))).toBe(false)
    const raw = reader.getByRole('link', { name: 'Raw' })
    await expect(raw).toHaveAttribute('href', new URL(url).pathname + '/raw')
    const rawText = await recipient.request.get(url + '/raw')
    expect(rawText.headers()['content-type']).toBe('text/plain; charset=utf-8')
    expect(await rawText.text()).toContain('<script>window.pasteRan = true</script>')
    expect(await reader.locator('.topbar').evaluate((bar) => getComputedStyle(bar).backgroundColor)).toBe(ownerBar)
    await expect(reader.locator('.brand-mark')).toHaveAttribute('data-logo', 'trays')
    const icons = reader.locator('link[rel~="icon"], link[rel="apple-touch-icon"]')
    await expect(icons).toHaveCount(4)
    for (const href of await icons.evaluateAll((links) => links.map((link) => (link as HTMLLinkElement).href))) {
      expect((await recipient.request.get(href)).status(), href).toBe(200)
    }
    await reader.getByRole('button', { name: 'Switch to dark mode' }).click()
    await expect(reader.locator('html')).toHaveClass('dark')

    const otherOwner = await recipient.newPage()
    await signIn(otherOwner, 'bob')
    await expect(otherOwner.getByText('No active shares')).toBeVisible()

    await page.getByRole('searchbox', { name: 'Search shares' }).fill('does not exist')
    await expect(page.getByText('No matching shares')).toBeVisible()
    await page.getByRole('searchbox', { name: 'Search shares' }).fill('BROWSER')
    await expect(page.getByRole('link', { name: 'Browser paste' })).toBeVisible()
    await page.getByRole('combobox', { name: 'Filter by share type' }).click()
    await page.getByRole('option', { name: 'Files', exact: true }).click()
    await expect(page.getByText('No matching shares')).toBeVisible()
    await page.getByRole('combobox', { name: 'Filter by share type' }).click()
    await page.getByRole('option', { name: 'Pastes', exact: true }).click()
    await page.getByRole('button', { name: 'Actions for Browser paste' }).click()
    await page.getByRole('menuitem', { name: 'Delete share' }).click()
    await page.route('**/api/shares/*', async (route) => {
      const result = await route.fetch()
      expect(result.status()).toBe(204)
      await route.abort()
    }, { times: 1 })
    const deletion = page.getByRole('alertdialog')
    await deletion.getByRole('button', { name: 'Delete share' }).click()
    await expect(deletion.getByRole('alert')).toBeVisible()
    await deletion.getByRole('button', { name: 'Delete share' }).click()
    await expect(page.getByText('Share deleted')).toBeVisible()
    await expect(page.getByRole('link', { name: 'Browser paste' })).toHaveCount(0)
    await expect(page.getByRole('heading', { name: 'Your link is ready' })).toHaveCount(0)
    await expect(page.getByRole('button', { name: 'Create link' })).toBeVisible()

    const preview = reader.locator('.recipient-share')
    const previewBounds = await preview.boundingBox()
    await holdResponse(reader, publicRequest, async () => {
      await reader.evaluate(() => window.dispatchEvent(new PageTransitionEvent('pageshow', { persisted: true })))
      await expect(openingShare).toHaveCSS('opacity', '1')
      await expect(reader.getByRole('heading', { name: 'Browser paste' })).toBeHidden()
      await expect(preview).toHaveCSS('visibility', 'hidden')
      const height = await preview.evaluate((element) => element.getBoundingClientRect().height)
      expect(height).toBe(previewBounds?.height)
    })
    await expect(reader.getByRole('heading', { name: 'Share unavailable' })).toBeVisible()
    await page.getByRole('button', { name: 'Sign out' }).click()
    await expect(page.getByRole('heading', { name: 'Sign in' })).toBeVisible()
    await expect(page).toHaveURL(/\/login$/)
  } finally {
    await recipient.close()
  }
})

test('shows opens and the most recent open on a narrow workspace', async ({ page, request }) => {
  await signIn(page)
  await page.getByRole('tab', { name: 'Paste text' }).click()
  await page.getByLabel('Share name (optional)').fill('Mobile activity')
  await page.getByLabel('Text or code').fill('activity example')
  await page.getByRole('button', { name: 'Create link' }).click()
  const url = await shareLink(page)
  const opened = await request.get(url + '/raw')
  expect(opened.status()).toBe(200)

  await page.setViewportSize({ width: 390, height: 844 })
  await page.reload()
  const row = page.getByRole('row').filter({ hasText: 'Mobile activity' })
  await expect(row.getByText(/1\sopen\s·\sLast\sopened\sjust\snow/)).toBeVisible()
})

test('uploads with a skewed clock and downloads nested Unicode files from the tree and ZIP', async ({ page, browser }, testInfo) => {
  await page.clock.setFixedTime(Date.now() + 2 * 60 * 60_000)
  await signIn(page)
  const folder = testInfo.outputPath('handoff')
  await mkdir(join(folder, 'assets', '子'), { recursive: true })
  await writeFile(join(folder, 'assets', '子', 'café.txt'), 'original file\n')
  await writeFile(join(folder, 'notes.txt'), 'notes')
  await page.getByLabel('Select a folder').setInputFiles(folder)
  await expect(page.getByLabel('Selected items')).toContainText('handoff/assets/子/café.txt')
  await page.getByRole('button', { name: 'Create link' }).click()
  const url = await shareLink(page)
  const recipient = await browser.newContext()
  try {
    const reader = await recipient.newPage()
    await reader.goto(url)
    const treeRowBorders = () => reader.locator('.recipient-panel .tree-row').evaluateAll((rows) =>
      rows.map((row) => {
        const style = getComputedStyle(row)
        return [style.borderTopWidth, style.borderBottomWidth]
      }),
    )
    await expect(reader.getByRole('heading', { name: 'handoff' })).toBeVisible()
    expect(await treeRowBorders()).toEqual([['0px', '0px'], ['1px', '0px'], ['1px', '0px']])
    await reader.getByRole('button', { name: 'assets' }).click()
    await reader.getByRole('button', { name: '子' }).click()
    const root = reader.getByRole('button', { name: 'handoff', exact: true })
    const fileLink = reader.getByRole('link', { name: 'Download handoff/assets/子/café.txt' })
    await expect(fileLink).toBeVisible()
    expect(await treeRowBorders()).toEqual([['0px', '0px'], ['1px', '0px'], ['1px', '0px'], ['1px', '0px'], ['1px', '0px']])
    await root.click()
    await expect(fileLink).toHaveCount(0)
    expect(await treeRowBorders()).toEqual([['0px', '0px']])
    await root.click()
    await expect(fileLink).toBeVisible()
    const attachment = reader.waitForEvent('download')
    await fileLink.click()
    const file = await attachment
    expect(file.suggestedFilename()).toBe('café.txt')
    expect(await readFile(await file.path(), 'utf8')).toBe('original file\n')
    const archive = reader.waitForEvent('download')
    await reader.getByRole('link', { name: 'Download ZIP' }).click()
    const zip = await archive
    expect(zip.suggestedFilename()).toBe('handoff.zip')
    execFileSync('python3', [
      '-c',
      "import sys, zipfile; z = zipfile.ZipFile(sys.argv[1]); assert z.read('handoff/assets/子/café.txt') == b'original file\\n'; assert z.read('handoff/notes.txt') == b'notes'",
      await zip.path(),
    ])
    await page.getByRole('button', { name: 'Actions for handoff' }).click()
    await page.getByRole('menuitem', { name: 'Delete share' }).click()
    await page.getByRole('alertdialog').getByRole('button', { name: 'Delete share' }).click()
    await expect(page.getByText('Share deleted')).toBeVisible()
    await reader.reload()
    await expect(reader.getByRole('heading', { name: 'Share unavailable' })).toBeVisible()
  } finally {
    await recipient.close()
  }
})

async function capture(page: Page, name: string, testInfo: TestInfo) {
  expect(await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth)).toBe(true)
  if (process.env.BINBIN_CAPTURE_DIR) {
    await page.screenshot({ path: join(process.env.BINBIN_CAPTURE_DIR, testInfo.title.split(' ')[0] + '-' + name + '.png'), fullPage: true, animations: 'disabled' })
  }
}

for (const layout of ['desktop-light', 'desktop-dark', 'mobile-light', 'mobile-dark']) {
  test(`${layout} tracks a real transfer, cancels and retries the same draft`, async ({ page, context, request }, testInfo) => {
    await page.setViewportSize(layout.startsWith('mobile') ? { width: 390, height: 844 } : { width: 1440, height: 900 })
    await signIn(page)
    if (layout.endsWith('dark')) await page.getByRole('button', { name: 'Switch to dark mode' }).click()
    const cdp = await context.newCDPSession(page)
    await cdp.send('Network.enable')
    await cdp.send('Network.emulateNetworkConditions', {
      offline: false, latency: 30, downloadThroughput: -1, uploadThroughput: 400 * 1024,
    })
    await page.getByLabel('Select files').setInputFiles({
      name: 'handoff-with-a-very-long-filename-for-the-current-release-build-and-verification.bin',
      mimeType: 'application/octet-stream',
      buffer: Buffer.alloc(3 * 1024 * 1024, 17),
    })
    const title = 'Transfer ' + layout
    await page.getByLabel('Share name (optional)').fill(title)
    const keys: string[] = []
    page.on('request', (pending) => {
      if (pending.method() === 'POST' && pending.url().endsWith('/api/shares/files')) {
        keys.push(pending.headers()['idempotency-key'])
      }
    })
    await page.getByRole('button', { name: 'Create link' }).click()
    const progress = page.getByRole('progressbar', { name: 'File upload progress' })
    await expect.poll(async () => Number(await progress.getAttribute('aria-valuenow'))).toBeGreaterThan(2)
    expect(Number(await progress.getAttribute('aria-valuenow'))).toBeLessThan(100)
    const transferDetails = page.locator('.transfer-heading > div > span')
    await expect(transferDetails).toHaveText(/· \d+% · [\d.,]+ (?:B|KiB|MiB|GiB|TiB)\/s$/)
    await expect(page.getByRole('button', { name: 'Choose files' })).toBeDisabled()
    await expect(page.getByRole('heading', { name: /Active shares/ })).toBeVisible()
    await expect.poll(async () => {
      const current = await page.request.get('/api/uploads/' + keys[0])
      return (await current.json()).state
    }).toBe('receiving')
    await capture(page, 'transfer', testInfo)
    await page.getByRole('button', { name: 'Cancel' }).click()
    await expect(page.getByRole('alert')).toHaveText('Upload canceled.')
    await expect(page.getByRole('button', { name: 'Retry' })).toBeFocused()
    await expect(page.getByLabel('Selected items')).toContainText('handoff-with-a-very-long-filename')
    await capture(page, 'retry', testInfo)
    if (layout === 'desktop-light') {
      type DropZone = HTMLElement & { rejectRead?: () => void }
      const dropZone = page.locator('.drop-area')
      await dropZone.evaluate((element: DropZone) => {
        const dataTransfer = new DataTransfer()
        dataTransfer.items.add(new File(['fixture'], 'fixture.txt'))
        const getEntry = DataTransferItem.prototype.webkitGetAsEntry
        DataTransferItem.prototype.webkitGetAsEntry = () => ({
          fullPath: '/folder',
          isFile: false,
          createReader: () => ({
            readEntries: (_: unknown, reject: (error: Error) => void) => {
              element.rejectRead = () => reject(new Error('Folder read interrupted'))
            },
          }),
        }) as FileSystemDirectoryEntry
        try {
          element.dispatchEvent(new DragEvent('drop', { bubbles: true, cancelable: true, dataTransfer }))
        } finally {
          DataTransferItem.prototype.webkitGetAsEntry = getEntry
        }
      })
      const retryButton = page.getByRole('button', { name: 'Retry' })
      await expect(retryButton).toBeDisabled()
      expect(keys).toHaveLength(1)
      await dropZone.evaluate((element: DropZone) => element.rejectRead?.())
      await expect(retryButton).toBeEnabled()
      await retryButton.focus()
    }
    await cdp.send('Network.emulateNetworkConditions', {
      offline: false, latency: 0, downloadThroughput: -1, uploadThroughput: -1,
    })
    await request.post('/__test/next-upload?fault=delay')
    await page.keyboard.press('Enter')
    await expect(page.locator('.transfer-heading strong')).toHaveText('Saving share…')
    await expect(progress).toHaveAttribute('aria-valuenow', '100')
    await expect(transferDetails).toHaveText(/ sent$/)
    await capture(page, 'saving', testInfo)
    const url = await shareLink(page)
    expect(keys).toHaveLength(2)
    expect(keys[0]).toBe(keys[1])
    await expect(page.getByRole('link', { name: new RegExp(title) })).toBeVisible()
    await capture(page, 'ready', testInfo)
    await page.goto(url)
    await expect(page.getByRole('heading', { name: title })).toBeVisible()
    await capture(page, 'recipient', testInfo)
  })
}

test('checks a lost commit response before repeating an upload', async ({ page, request }) => {
  await signIn(page)
  const attempts: string[] = []
  page.on('request', (pending) => {
    if (pending.method() === 'POST' && pending.url().endsWith('/api/shares/files')) attempts.push(pending.url())
  })
  await page.getByLabel('Select files').setInputFiles({
    name: 'lost-response.txt', mimeType: 'text/plain', buffer: Buffer.from('one commit'),
  })
  await request.post('/__test/next-upload?fault=lose')
  await page.getByRole('button', { name: 'Create link' }).click()
  await expect(page.getByRole('alert')).toContainText('Could not confirm the upload outcome')
  await expect(page.getByLabel('Share name (optional)')).toBeDisabled()
  await expect(page.getByRole('button', { name: 'Choose files' })).toBeDisabled()
  await expect(page.getByRole('tab', { name: 'Paste text' })).toBeDisabled()
  await page.getByRole('button', { name: 'Check status' }).click()
  await shareLink(page)
  await expect(page.getByRole('link', { name: 'lost-response.txt' })).toHaveCount(1)
  expect(attempts).toHaveLength(1)
})


test('reconciles an unreadable confirmation after the upload commits', async ({ page }) => {
  await signIn(page)
  let attempts = 0
  await page.route('**/api/shares/files', async (route) => {
    attempts++
    const result = await route.fetch()
    expect(result.status()).toBe(201)
    await route.fulfill({ status: 201, contentType: 'application/json', body: '{' })
  })
  await page.getByLabel('Select files').setInputFiles({
    name: 'invalid-confirmation.txt', mimeType: 'text/plain', buffer: Buffer.from('one commit'),
  })
  await page.getByRole('button', { name: 'Create link' }).click()
  await shareLink(page)
  await expect(page.getByRole('link', { name: 'invalid-confirmation.txt' })).toHaveCount(1)
  expect(attempts).toBe(1)
})

for (const failure of ['lost', 'malformed'] as const) test(`recovers the original paste link after a ${failure} creation response`, async ({ page }) => {
  await signIn(page)
  let original = ''
  await page.route('**/api/shares/pastes', async (route) => {
    const response = await route.fetch()
    expect(response.status()).toBe(201)
    original = (await response.json()).url
    if (failure === 'lost') await route.abort()
    else await route.fulfill({ status: 201, json: { kind: 'paste' } })
  }, { times: 1 })

  const title = `Paste with a ${failure} response`
  await page.getByRole('tab', { name: 'Paste text' }).click()
  await page.getByLabel('Share name (optional)').fill(title)
  await page.getByLabel('Text or code').fill('store these bytes once')
  const create = page.getByRole('button', { name: 'Create link' })
  await create.click()
  await expect(page.getByRole('alert')).toContainText(failure === 'lost' ? 'Could not reach Binbin' : 'Could not read the paste confirmation')
  await expect(page.getByLabel('Text or code')).toHaveValue('store these bytes once')
  await create.click()
  expect(await shareLink(page)).toBe(original)
  await expect(page.getByRole('link', { name: title, exact: true })).toHaveCount(1)
})

test('starts each page of a long paste at the top', async ({ page }) => {
  await signIn(page, 'bob')
  const text = Array.from({ length: 2050 }, (_, i) => `Line ${i + 1}`).join('\r\n')
  const response = await page.request.post('/api/shares/pastes', {
    headers: { Origin: new URL(page.url()).origin },
    data: { title: 'Long paste', text, language: 'text' },
  })
  expect(response.status()).toBe(201)
  await page.goto((await response.json()).url)
  const contents = page.getByLabel('Paste contents')
  await expect(contents).toContainText('Line 1000')
  await contents.evaluate((block) => { block.scrollTop = block.scrollHeight })
  expect(await contents.evaluate((block) => block.scrollTop)).toBeGreaterThan(0)
  await page.getByRole('button', { name: 'Next', exact: true }).click()
  await expect(contents).toContainText('Line 1001')
  expect(await contents.evaluate((block) => block.scrollTop)).toBe(0)
  await page.getByRole('button', { name: 'Next', exact: true }).click()
  await expect(page.getByText('Lines 2001–2050 of 2050')).toBeVisible()
  await expect(contents).toContainText('Line 2050')
  await expect(page.getByRole('button', { name: 'Next', exact: true })).toBeDisabled()
})

async function seedPaginatedShares(page: Page, owner: string) {
  await signIn(page, owner)
  const origin = new URL(page.url()).origin
  for (let i = 0; i < 41; i++) {
    const response = await page.request.post('/api/shares/pastes', {
      headers: { Origin: origin },
      data: { title: `Pagination sample ${i}`, text: 'sample', language: 'text' },
    })
    expect(response.status()).toBe(201)
  }
  await page.reload()
}

test('pastes clipboard images, assigns distinct names, and uploads a renamed image', async ({ page, context }) => {
  await signIn(page)
  await context.grantPermissions(['clipboard-read', 'clipboard-write'])
  await page.evaluate(async () => {
    const canvas = document.createElement('canvas')
    canvas.width = canvas.height = 1
    const image = await new Promise<Blob>((resolve, reject) => {
      canvas.toBlob((blob) => blob ? resolve(blob) : reject(new Error('Could not create clipboard image.')))
    })
    await navigator.clipboard.write([new ClipboardItem({ 'image/png': image })])
  })
  const title = page.getByLabel('Share name (optional)')
  await title.focus()
  await page.keyboard.press('ControlOrMeta+V')
  const staged = page.getByRole('region', { name: 'Selected items' })
  await expect(staged).toHaveCount(0)
  await page.getByRole('tab', { name: 'Upload files' }).focus()
  await page.keyboard.press('ControlOrMeta+V')
  await expect(staged.getByText('1 file', { exact: false })).toBeVisible()
  await page.keyboard.press('ControlOrMeta+V')
  await expect(staged.getByRole('listitem')).toHaveCount(2)
  const renameButtons = staged.getByRole('button', { name: /^Rename / })
  const firstName = (await renameButtons.first().getAttribute('aria-label'))!.slice('Rename '.length)
  const secondName = (await renameButtons.last().getAttribute('aria-label'))!.slice('Rename '.length)
  expect(firstName).not.toEqual(secondName)
  await renameButtons.first().click()
  const filename = staged.getByRole('textbox', { name: 'Filename' })
  await expect(filename).toBeFocused()
  await filename.fill(secondName.toUpperCase())
  await filename.press('Enter')
  await expect(page.getByRole('alert')).toContainText('already in use')
  await filename.fill('Screenshot for review.png')
  await filename.press('Enter')
  await expect(staged.getByRole('button', { name: 'Rename Screenshot for review.png' })).toBeFocused()
  await page.getByRole('button', { name: 'Create link' }).click()
  await page.goto(await shareLink(page))
  const download = page.getByRole('link', { name: 'Download Screenshot for review.png' })
  const image = await page.request.get((await download.getAttribute('href'))!)
  expect(image.ok()).toBe(true)
  expect((await image.body()).subarray(0, 8)).toEqual(Buffer.from([137, 80, 78, 71, 13, 10, 26, 10]))
})

test('sorts matching shares across pages and resets pagination when the order changes', async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 })
  await seedPaginatedShares(page, 'pagination-sort')
  await page.getByRole('searchbox', { name: 'Search shares' }).fill('sample')
  await page.getByRole('combobox', { name: 'Filter by share type' }).click()
  await page.getByRole('option', { name: 'Pastes', exact: true }).click()
  const sort = page.getByRole('combobox', { name: 'Sort shares' })
  const rows = page.getByRole('table', { name: 'Active shares' }).getByRole('link')
  const previous = page.getByRole('button', { name: 'Previous', exact: true })
  await sort.click()
  await page.getByRole('option', { name: 'Name A–Z' }).click()
  await expect(rows.first()).toContainText('Pagination sample 0')
  await expect(rows.last()).toContainText('Pagination sample 8')
  await page.getByRole('button', { name: 'Next', exact: true }).click()
  await expect(rows).toHaveCount(1)
  await expect(rows.first()).toContainText('Pagination sample 9')
  await expect(previous).toBeEnabled()
  await sort.click()
  await page.getByRole('option', { name: 'Name Z–A' }).click()
  await expect(rows).toHaveCount(40)
  await expect(rows.first()).toContainText('Pagination sample 9')
  await expect(previous).toBeDisabled()
})

test('keeps the table and pagination in place while a new query loads', async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 })
  await page.emulateMedia({ reducedMotion: 'reduce' })
  await seedPaginatedShares(page, 'pagination-loading')
  const next = page.getByRole('button', { name: 'Next', exact: true })
  await expect(next).toBeEnabled()
  const search = page.getByRole('searchbox', { name: 'Search shares' })
  const table = page.locator('.shares-table')
  const pagination = page.getByRole('navigation', { name: 'Share pages' })
  const tableBounds = await table.boundingBox()
  const paginationBounds = await pagination.boundingBox()
  await holdResponse(page, (url) => url.pathname === '/api/shares' && url.searchParams.get('q') === 'nothing to find', async () => {
    await search.fill('nothing to find')
    const loading = page.getByRole('status').filter({ hasText: 'Loading shares…' })
    await expect(loading).toHaveCSS('opacity', '1')
    await expect(loading.locator('svg')).toHaveCSS('animation-name', 'none')
    await expect(next).toBeDisabled()
    await expect(page.getByRole('link', { name: /Pagination sample/ })).toHaveCount(0)
    await expect(search).toBeFocused()
    expect(await table.boundingBox()).toEqual(tableBounds)
    expect(await pagination.boundingBox()).toEqual(paginationBounds)
  })
  await expect(page.getByText('No matching shares')).toBeVisible()
})


test('keeps the original retry key when status is missing', async ({ page }) => {
  await signIn(page, 'carol')
  const keys: string[] = []
  page.on('request', (pending) => {
    if (pending.method() === 'POST' && pending.url().endsWith('/api/shares/files')) {
      keys.push(pending.headers()['idempotency-key'])
    }
  })
  await page.route('**/api/shares/files', (route) => route.abort(), { times: 1 })
  await page.route('**/api/uploads/*', (route) => route.fulfill({ status: 503 }), { times: 1 })
  await page.getByLabel('Select files').setInputFiles({
    name: 'did-not-upload.txt', mimeType: 'text/plain', buffer: Buffer.from('retained draft'),
  })
  await page.getByRole('button', { name: 'Create link' }).click()
  await expect(page.getByLabel('Share name (optional)')).toBeDisabled()
  await page.getByRole('button', { name: 'Check status' }).click()
  await expect(page.getByRole('alert')).toHaveText('No link is confirmed yet. Retry this upload.')
  await expect(page.getByLabel('Share name (optional)')).toBeDisabled()
  expect(keys).toHaveLength(1)
  await page.getByRole('button', { name: 'Retry' }).click()
  await shareLink(page)
  expect(keys).toHaveLength(2)
  expect(keys[1]).toBe(keys[0])
})

test('switches accounts across tabs and rejects stale workspace requests', async ({ page, context }) => {
  await signIn(page, 'carol')
  const before = await page.request.get('/api/session')
  const ownerId = (await before.json()).userId
  await page.getByLabel('Select files').setInputFiles({
    name: 'carol-draft.txt', mimeType: 'text/plain', buffer: Buffer.from('carol only'),
  })
  await expect(page.getByLabel('Selected items')).toContainText('carol-draft.txt')

  const other = await context.newPage()
  await other.goto('/')
  await expect(other.getByRole('banner')).toContainText('carol')
  await other.getByRole('button', { name: 'Sign out' }).click()
  await expect(page.getByRole('heading', { name: 'Sign in' })).toBeVisible()
  await signIn(other, 'bob')
  await expect(page.getByRole('banner')).toContainText('bob')
  await expect(page.getByLabel('Selected items')).toHaveCount(0)

  const headers = { Origin: new URL(other.url()).origin, 'x-binbin-owner': ownerId }
  const rejected = await page.request.post('/api/shares/pastes', {
    headers, data: { title: 'stale draft', text: 'carol only', language: 'text' },
  })
  expect(rejected.status()).toBe(409)
  expect((await rejected.json()).code).toBe('session_changed')
  const staleLogout = await page.request.post('/api/logout', { headers })
  expect(staleLogout.status()).toBe(409)
  const session = await other.request.get('/api/session')
  expect((await session.json()).username).toBe('bob')
})

test('a delayed logout keeps a newer login active in both tabs', async ({ page, context }) => {
  await signIn(page, 'carol')
  let confirmCommit!: () => void
  let sendResponse!: () => void
  const committed = new Promise<void>((resolve) => { confirmCommit = resolve })
  const deliver = new Promise<void>((resolve) => { sendResponse = resolve })
  await page.route('**/api/logout', async (route) => {
    const response = await route.fetch()
    expect(response.status()).toBe(204)
    confirmCommit()
    await deliver
    await route.fulfill({ response })
  })
  try {
    await page.getByRole('button', { name: 'Sign out' }).click()
    await committed
    const newer = await context.newPage()
    await signIn(newer, 'bob')
    await expect(page.getByRole('banner')).toContainText('bob')
    await expect(page.getByRole('button', { name: 'Sign out' })).toBeDisabled()
    sendResponse()
    await expect(page.getByRole('button', { name: 'Sign out' })).toBeEnabled()
    await expect(page.getByRole('banner')).toContainText('bob')
    const session = await newer.request.get('/api/session')
    expect(session.status()).toBe(200)
    expect((await session.json()).username).toBe('bob')
  } finally {
    sendResponse()
  }
})


test('opens the workspace using the current session after sign-in', async ({ page }) => {
  const staleOwner = '00000000000000000000000000000000'
  const staleRequests: string[] = []
  page.on('request', (pending) => {
    if (pending.headers()['x-binbin-owner'] === staleOwner) staleRequests.push(pending.url())
  })
  await page.route('**/api/login', async (route) => {
    const response = await route.fetch()
    const result = await response.json()
    await route.fulfill({ response, json: { ...result, userId: staleOwner, username: 'previous owner' } })
  }, { times: 1 })
  await signIn(page, 'carol')
  await expect(page.getByRole('banner')).toContainText('carol')
  await expect(page.locator('.shares-table')).toHaveAttribute('aria-busy', 'false')
  expect(staleRequests).toHaveLength(0)
})


test('offers recovery when session confirmation fails after a successful sign-in', async ({ page }) => {
  await page.goto('/login')
  await expect(page.getByRole('heading', { name: 'Sign in' })).toBeVisible()
  await page.route('**/api/login', async (route) => {
    const response = await route.fetch()
    await route.fulfill({ response, body: '{' })
  }, { times: 1 })
  await page.route('**/api/session', (route) => route.fulfill({ status: 503 }), { times: 1 })
  await page.getByLabel('Username').fill('carol')
  await page.getByLabel('Password').fill('playwright-password')
  await page.getByRole('button', { name: 'Sign in' }).click()
  await expect(page.getByRole('alert')).toHaveText('Could not confirm your session. Try again.')
  await page.getByRole('button', { name: 'Try again' }).click()
  await expect(page.getByRole('banner')).toContainText('carol')
})

test('releases an uncertain draft for editing and retires its previous key', async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 })
  await signIn(page, 'carol')
  const keys: string[] = []
  page.on('request', (pending) => {
    if (pending.method() === 'POST' && pending.url().endsWith('/api/shares/files')) {
      keys.push(pending.headers()['idempotency-key'])
    }
  })
  await page.route('**/api/shares/files', (route) => route.abort(), { times: 1 })
  await page.getByLabel('Select files').setInputFiles({
    name: 'before-renaming.txt', mimeType: 'text/plain', buffer: Buffer.from('retained draft'),
  })
  await page.getByRole('button', { name: 'Create link' }).click()
  const edit = page.getByRole('button', { name: 'Edit draft' })
  await expect(edit).toBeVisible()
  expect(await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth)).toBe(true)
  await edit.click()
  const title = page.getByLabel('Share name (optional)')
  await expect(title).toBeFocused()
  await expect(page.getByLabel('Selected items')).toContainText('before-renaming.txt')
  const status = await page.request.get('/api/uploads/' + keys[0])
  expect((await status.json()).state).toBe('revoked')
  await title.fill('Renamed draft')
  await page.getByRole('button', { name: 'Create link' }).click()
  await shareLink(page)
  expect(keys).toHaveLength(2)
  expect(keys[1]).not.toBe(keys[0])
})


test('explains a missing session cookie after sign-in', async ({ page }) => {
  await page.goto('/login')
  await expect(page.getByRole('heading', { name: 'Sign in' })).toBeVisible()
  await page.route('**/api/session', (route) => route.fulfill({
    status: 401, json: { code: 'sign_in_required', message: 'Sign in to continue.' },
  }), { times: 1 })
  await page.getByLabel('Username').fill('bob')
  await page.getByLabel('Password').fill('playwright-password')
  await page.getByRole('button', { name: 'Sign in' }).click()
  await expect(page.getByRole('alert')).toContainText('Check that cookies are enabled')
  await expect(page.getByRole('button', { name: 'Sign in' })).toBeEnabled()
})

test('preserves search focus after zero-result clears and keeps pagination on tab return', async ({ page }) => {
  await seedPaginatedShares(page, 'pagination-focus')
  const search = page.getByRole('searchbox', { name: 'Search shares' })
  await search.focus()
  await search.fill('no-such-share-xyz')
  await expect(page.getByText('No matching shares')).toBeVisible()
  await search.fill('')
  await expect(search).toBeVisible()
  await expect(search).toBeFocused()

  const next = page.getByRole('button', { name: 'Next', exact: true })
  await expect(next).toBeEnabled()
  await next.click()
  const prev = page.getByRole('button', { name: 'Previous', exact: true })
  await expect(prev).toBeEnabled()
  const firstShare = page.locator('.shares-table tbody a.share-name').first()
  const pageTwoFirst = await firstShare.textContent()
  await holdResponse(page, (url) => url.pathname === '/api/shares' && url.searchParams.has('before'), async () => {
    await page.evaluate(() => document.dispatchEvent(new Event('visibilitychange')))
    await expect(page.locator('.shares-table')).toHaveAttribute('aria-busy', 'true')
    await expect(firstShare).toHaveText(pageTwoFirst ?? '')
    await expect(page.getByRole('status').filter({ hasText: 'Loading shares…' })).toHaveCount(0)
  })
  await expect(prev).toBeEnabled()
  await expect(firstShare).toHaveText(pageTwoFirst ?? '')

  await page.locator('.shares-table tbody tr').first().getByRole('button', { name: /^Actions for / }).click()
  await page.getByRole('menuitem', { name: 'Edit share' }).click()
  const rename = page.getByRole('dialog', { name: 'Edit share' })
  await rename.getByLabel('Name', { exact: true }).fill('Renamed on page two')
  await rename.getByRole('button', { name: 'Save' }).click()
  await expect(page.getByRole('link', { name: 'Renamed on page two', exact: true })).toBeVisible()
  await expect(prev).toBeEnabled()
})

test('renames a file share and opens its files inline or as downloads', async ({ page, browser }) => {
  const pkg = JSON.parse(await readFile(new URL('../package.json', import.meta.url), 'utf8')) as { version: string }
  const versionLabel = `binbin v${process.env.BINBIN_VERSION || pkg.version}`
  await signIn(page)
  await expect(page.getByRole('contentinfo')).toHaveText(versionLabel)
  const titleInput = page.getByLabel('Share name (optional)')
  await expect(titleInput).toBeVisible()

  const sampleVideo = await readFile(new URL('./fixtures/sample.webm', import.meta.url))
  await titleInput.fill('Initial file share')
  await page.getByLabel('Select files').setInputFiles([
    { name: 'hello.txt', mimeType: 'text/plain', buffer: Buffer.from('hello inline') },
    { name: 'sandboxed.html', mimeType: 'text/html', buffer: Buffer.from('<!doctype html><p>safe body</p><script>window.scriptRan = true</script>') },
    { name: 'sample.webm', mimeType: 'video/webm', buffer: sampleVideo },
  ])
  await page.getByRole('button', { name: 'Create link' }).click()
  const url = await shareLink(page)
  await expect(page.locator('.receipt-heading p')).toHaveText('Initial file share')

  await page.getByRole('button', { name: 'Actions for Initial file share' }).click()
  await page.getByRole('menuitem', { name: 'Edit share' }).click()
  const dialog = page.getByRole('dialog', { name: 'Edit share' })
  const renameInput = dialog.getByLabel('Name', { exact: true })
  const save = dialog.getByRole('button', { name: 'Save' })
  await expect(renameInput).toBeFocused()
  await expect(renameInput).toHaveValue('Initial file share')
  await renameInput.fill('a'.repeat(121))
  await save.click()
  await expect(dialog.getByRole('alert')).toContainText('up to 120 characters')
  await expect(renameInput).toBeEditable()
  const renamedTitle = 'Renamed file share ' + '📁'.repeat(101)
  await renameInput.fill(renamedTitle)
  await dialog.getByRole('combobox', { name: 'Expires' }).click()
  await page.getByRole('option', { name: 'In 1 hour from now' }).click()
  await save.click()

  await expect(page.getByText('Share updated')).toBeVisible()
  await expect(page.getByRole('link', { name: renamedTitle })).toBeVisible()
  await expect(page.locator('.share-expiry')).toHaveText(/expires in (1h|59m)/)
  await expect(page.locator('.receipt-heading p')).toHaveText(renamedTitle)

  const recipient = await browser.newContext()
  try {
    const reader = await recipient.newPage()
    await reader.goto(url)
    await expect(reader.getByRole('heading', { name: renamedTitle })).toBeVisible()
    await expect(reader.getByRole('contentinfo')).toHaveText(versionLabel)

    // Clicking filename opens inline in a new tab
    const txtPopupPromise = recipient.waitForEvent('page')
    await reader.getByRole('link', { name: 'hello.txt', exact: true }).click()
    const txtTab = await txtPopupPromise
    await txtTab.waitForLoadState()
    await expect(txtTab.locator('body')).toContainText('hello inline')
    await txtTab.close()

    // Clicking HTML filename opens inline in a new tab with sandbox CSP blocking scripts
    const htmlPopupPromise = recipient.waitForEvent('page')
    await reader.getByRole('link', { name: 'sandboxed.html', exact: true }).click()
    const htmlTab = await htmlPopupPromise
    await htmlTab.waitForLoadState()
    await expect(htmlTab.locator('body')).toContainText('safe body')
    expect(await htmlTab.evaluate(() => Object.hasOwn(window, 'scriptRan'))).toBe(false)
    await htmlTab.close()

    // Clicking video filename opens inline, uses byte-range responses, and seeks without CORS errors
    const videoLink = reader.getByRole('link', { name: 'sample.webm', exact: true })
    const videoHref = await videoLink.getAttribute('href')
    expect(videoHref).toBeTruthy()
    const videoPath = new URL(videoHref!, reader.url()).pathname
    const videoResponses: {
      status: number
      contentType?: string
      acceptRanges?: string
      contentRange?: string
      csp?: string
    }[] = []
    const videoErrors: string[] = []
    const onResponse = (response: Response) => {
      if (new URL(response.url()).pathname === videoPath) {
        videoResponses.push({
          status: response.status(),
          contentType: response.headers()['content-type'],
          acceptRanges: response.headers()['accept-ranges'],
          contentRange: response.headers()['content-range'],
          csp: response.headers()['content-security-policy'],
        })
      }
    }
    const onPage = (popup: Page) => {
      popup.on('console', (message) => {
        if (message.type() === 'error') videoErrors.push(message.text())
      })
      popup.on('pageerror', (error) => {
        videoErrors.push(error.message)
      })
    }
    recipient.on('response', onResponse)
    recipient.on('page', onPage)
    let videoTab: Page | undefined
    try {
      const videoPopupPromise = recipient.waitForEvent('page')
      await videoLink.click()
      videoTab = await videoPopupPromise
      const video = videoTab.locator('video')
      await expect(video).toBeVisible()
      await expect.poll(async () => video.evaluate((el: HTMLVideoElement) => (
        el.readyState >= 1 && el.seekable.length > 0 && el.seekable.end(0) >= 4.5
      ))).toBe(true)
      await video.evaluate((el: HTMLVideoElement) => {
        el.pause()
        el.currentTime = 4
      })
      await expect.poll(async () => video.evaluate((el: HTMLVideoElement) => (
        !el.seeking && el.readyState >= 2 && el.currentTime >= 3.5 && el.error === null
      ))).toBe(true)
      expect(videoResponses.length).toBeGreaterThan(0)
      expect(videoResponses.every((r) => (
        r.status < 400
        && r.contentType === 'video/webm'
        && r.acceptRanges === 'bytes'
        && Boolean(r.csp && !r.csp.startsWith('sandbox;') && r.csp.includes("media-src 'self'"))
      ))).toBe(true)
      expect(videoResponses.some((r) => (
        r.status === 206 && Boolean(r.contentRange && /^bytes \d+-\d+\/\d+$/.test(r.contentRange))
      ))).toBe(true)
      expect(videoErrors).toEqual([])
    } finally {
      recipient.off('response', onResponse)
      recipient.off('page', onPage)
      await videoTab?.close()
    }

    // Clicking the download button forces a download
    const downloadPromise = reader.waitForEvent('download')
    await reader.getByRole('link', { name: 'Download hello.txt' }).click()
    const download = await downloadPromise
    expect(download.suggestedFilename()).toBe('hello.txt')
    expect(await readFile(await download.path(), 'utf8')).toBe('hello inline')
  } finally {
    await recipient.close()
  }
})

test('refreshes active shares and clears the ready link at expiry', async ({ page }) => {
  const createdAt = Date.now()
  await page.clock.install({ time: createdAt + 2 * 60 * 60_000 })
  await signIn(page)
  const lifetime = 5 * 60_000
  const share: OwnedShare = {
    id: 'expiry-fixture', title: 'Expiring workspace paste', kind: 'paste', url: new URL('/s/expiry-fixture', page.url()).href,
    createdAt, expiresAt: createdAt + lifetime, expiresInMs: lifetime, fileCount: 0, totalBytes: 0, lineCount: 1,
    hasFolders: false, openCount: 0, lastOpenedAt: null,
  }
  let published = false
  let expired = false
  await page.route('**/api/shares/pastes', async (route) => {
    expect(route.request().postDataJSON().expiresIn).toBe('1h')
    published = true
    await route.fulfill({ status: 201, json: share })
  })
  await page.route('**/api/shares/expiry-fixture', (route) => route.fulfill({ json: share }))
  await page.route((url) => url.pathname === '/api/shares', (route) => {
    const active = published && !expired
    return route.fulfill({ json: {
      items: active ? [share] : [], next: null, total: active ? 1 : 0,
      nextExpiryInMs: active ? lifetime : null,
      serverTime: createdAt,
    } })
  })

  await page.getByRole('tab', { name: 'Paste text' }).click()
  await page.getByLabel('Text or code').fill('expiring example')
  await page.getByRole('combobox', { name: 'Link expires' }).click()
  await page.getByRole('option', { name: 'Expires in 1 hour' }).click()
  await page.getByRole('button', { name: 'Create link' }).click()
  await expect(page.getByRole('heading', { name: 'Your link is ready' })).toBeVisible()
  await expect(page.getByRole('link', { name: share.title })).toBeVisible()
  await expect(page.locator('.share-expiry')).toHaveText('expires in 5m')
  await page.getByRole('button', { name: 'Actions for ' + share.title }).click()
  await page.getByRole('menuitem', { name: 'Edit share' }).click()
  const dialog = page.getByRole('dialog', { name: 'Edit share' })
  await expect(dialog.getByRole('combobox', { name: 'Expires' })).toHaveText('Keep current · in 5m')
  await dialog.getByRole('button', { name: 'Cancel' }).click()

  const elapsed = 2 * 60_000
  await page.clock.fastForward(elapsed)
  await expect(page.locator('.share-expiry')).toHaveText('expires in 3m')

  expired = true
  await page.clock.fastForward(lifetime - elapsed + 1000)
  await expect(page.getByText('No active shares')).toBeVisible()
  await expect(page.getByRole('textbox', { name: 'Share link' })).toHaveCount(0)
})

async function editShare(page: Page, title: string, nextTitle: string, expiry?: string) {
  await page.getByRole('button', { name: `Actions for ${title}` }).click()
  await page.getByRole('menuitem', { name: 'Edit share' }).click()
  const dialog = page.getByRole('dialog', { name: 'Edit share' })
  await dialog.getByLabel('Name', { exact: true }).fill(nextTitle)
  if (expiry) {
    await dialog.getByRole('combobox', { name: 'Expires' }).click()
    await page.getByRole('option', { name: expiry, exact: true }).click()
  }
  await dialog.getByRole('button', { name: 'Save' }).click()
}

test('applies expiry edits from another tab to the ready link', async ({ page, context }) => {
  await page.clock.install()
  await signIn(page, 'carol')
  const editor = await context.newPage()
  await editor.goto('/')
  await expect(editor.getByRole('heading', { name: 'New share' })).toBeVisible()
  await page.getByRole('tab', { name: 'Paste text' }).click()
  await page.getByLabel('Share name (optional)').fill('Created in the first tab')
  await page.getByLabel('Text or code').fill('cross-tab expiry example')
  await page.getByRole('button', { name: 'Create link' }).click()
  const url = await shareLink(page)

  await expect(editor.getByRole('link', { name: 'Created in the first tab' })).toBeVisible()
  await editShare(editor, 'Created in the first tab', 'Edited in the second tab', 'In 1 hour from now')
  await expect(page.locator('.receipt-heading p')).toHaveText('Edited in the second tab')
  await expect(page.getByRole('textbox', { name: 'Share link' })).toHaveValue(url)

  await page.clock.fastForward(60 * 60_000 + 1000)
  await expect(page.getByRole('textbox', { name: 'Share link' })).toHaveCount(0)
})

test('a late edit response cannot restore an older receipt expiry', async ({ page, context }) => {
  await page.clock.install()
  await signIn(page, 'carol')
  await page.getByRole('tab', { name: 'Paste text' }).click()
  await page.getByLabel('Share name (optional)').fill('Concurrent edit example')
  await page.getByLabel('Text or code').fill('keep the newest expiry')
  await page.getByRole('button', { name: 'Create link' }).click()
  const url = await shareLink(page)

  let firstCommitted = false
  let releaseFirst = () => {}
  const holdFirst = new Promise<void>((resolve) => { releaseFirst = resolve })
  await page.route('**/api/shares/*', async (route) => {
    if (route.request().method() !== 'PATCH') return route.continue()
    const response = await route.fetch()
    expect(response.ok()).toBe(true)
    firstCommitted = true
    await holdFirst
    await route.fulfill({ response })
  })
  try {
    await editShare(page, 'Concurrent edit example', 'Earlier expiring edit', 'In 1 hour from now')
    await expect.poll(() => firstCommitted).toBe(true)
    const editor = await context.newPage()
    await editor.goto('/')
    await editShare(editor, 'Earlier expiring edit', 'Latest permanent edit', 'Never')
    await expect(page.locator('.receipt-heading p')).toHaveText('Latest permanent edit')

    releaseFirst()
    await expect(page.getByText('Share updated', { exact: true })).toBeVisible()
    await page.clock.fastForward(60 * 60_000 + 1000)
    await expect(page.locator('.receipt-heading p')).toHaveText('Latest permanent edit')
    await expect(page.getByRole('textbox', { name: 'Share link' })).toHaveValue(url)
  } finally {
    releaseFirst()
  }
})

for (const [action, testName] of [
  ['restore', 'restores an untouched receipt after a delayed expiry extension'],
  ['edit', 'keeps draft edits visible after a delayed expiry extension'],
  ['switch tabs', 'keeps the selected draft tab focused after a delayed expiry extension'],
  ['rename', 'keeps the original expiry after a delayed rename'],
] as const) test(testName, async ({ page, context }) => {
  const title = `Receipt before ${action}`
  const extendedTitle = `Extended ${title}`
  await page.clock.install()
  await signIn(page, 'carol')
  const editor = await context.newPage()
  await editor.goto('/')
  await page.getByRole('tab', { name: 'Paste text' }).click()
  await page.getByLabel('Share name (optional)').fill(title)
  await page.getByLabel('Text or code').fill('keep the same link')
  await page.getByRole('combobox', { name: 'Link expires' }).click()
  await page.getByRole('option', { name: 'Expires in 1 hour' }).click()
  await page.getByRole('button', { name: 'Create link' }).click()
  const url = await shareLink(page)

  let fetched = false
  let release!: () => void
  const allowed = new Promise<void>((resolve) => { release = resolve })
  await page.route('**/api/shares/*', async (route) => {
    if (route.request().method() !== 'GET') return route.continue()
    const response = await route.fetch()
    expect(response.ok()).toBe(true)
    fetched = true
    await allowed
    await route.fulfill({ response })
  })
  try {
    await editShare(editor, title, extendedTitle, action === 'rename' ? undefined : 'Never')
    await expect.poll(() => fetched).toBe(true)
    if (action === 'rename') {
      await page.clock.fastForward(59 * 60_000)
      release()
      await expect(page.locator('.receipt-heading p')).toHaveText(extendedTitle)
      await page.clock.fastForward(2 * 60_000)
      await expect(page.getByRole('textbox', { name: 'Share link' })).toHaveCount(0)
      return
    }
    await page.clock.fastForward(60 * 60_000 + 1000)
    await expect(page.getByRole('textbox', { name: 'Share link' })).toHaveCount(0)
    const name = page.getByLabel('Share name (optional)')
    const paste = page.getByLabel('Text or code')
    if (action === 'edit') await name.fill('New file draft')
    if (action === 'switch tabs') {
      await page.getByRole('tab', { name: 'Paste text' }).click()
      await paste.focus()
    }
    const refreshed = page.waitForResponse((response) => /\/api\/shares\/[^/]+$/.test(response.url()))
    release()
    await (await refreshed).finished()
    if (action !== 'restore') {
      await page.evaluate(() => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))))
      if (action === 'edit') await expect(name).toHaveValue('New file draft')
      await expect(action === 'edit' ? name : paste).toBeFocused()
    } else {
      await expect(page.locator('.receipt-heading p')).toHaveText(extendedTitle)
      await expect(page.getByRole('textbox', { name: 'Share link' })).toHaveValue(url)
    }
  } finally {
    release()
  }
})
