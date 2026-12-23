-- Run cases of vi visual mode in Neovim, and write what Neovim does.
--
--   nvim --headless --clean -l run_cases.lua CASES.json RESULTS.json
--
-- CASES.json holds a list of cases. Each case has `text`, the start of the
-- cursor as `line` and `column` (both from 0, in chars), and `keys`, a list of
-- keys in Vim notation, such as "v", "<Esc>", and "<CR>". A key such as
-- "<LeftDrag 2 10>" is a pointer event at a row and a column of the screen,
-- both from 0. The test in `tests/vim_diff.rs` writes the cases and reads the
-- results.
--
-- RESULTS.json holds one result for each case:
--
-- * `mode`: the mode at the end, as `mode()` gives it.
-- * `text`: the lines of the buffer, joined with "\n".
-- * `cursor`: the cursor as [line, column], from 0, in chars.
-- * In visual mode, `start`: the first position of the selection, and
--   `yank`: what `y` yanks from it. Together they give the selected range.
--
-- The options match the editor: an inclusive selection, a shift of four
-- spaces, no automatic indent, and 'nostartofline', Neovim's default.
--
-- A case with pointer events runs in a second Neovim, which has a screen of 80
-- by 24 cells and takes the events through its API. That one loads this file
-- too, with `vim.g.vim_diff_child` set, for the functions that run a case.

local function read(path)
  local file = assert(io.open(path, 'rb'))
  local data = file:read('*a')
  file:close()
  return data
end

local function write(path, data)
  local file = assert(io.open(path, 'wb'))
  file:write(data)
  file:close()
end

local function setup()
  vim.o.selection = 'inclusive'
  vim.o.shiftwidth = 4
  vim.o.tabstop = 4
  vim.o.softtabstop = 0
  vim.o.expandtab = true
  vim.o.shiftround = false
  vim.o.autoindent = false
  vim.o.smartindent = false
  vim.o.cindent = false
  vim.o.indentexpr = ''
  vim.o.startofline = false
  vim.o.whichwrap = 'b,s'
  vim.o.virtualedit = ''
  vim.o.wrapscan = true
  vim.o.ignorecase = false
  vim.o.smartcase = false
  vim.o.incsearch = false
  vim.o.hlsearch = false
  vim.o.magic = true
  vim.o.joinspaces = false
  vim.o.textwidth = 0
  vim.o.wrapmargin = 0
  vim.o.formatoptions = ''
  vim.o.more = false
  vim.o.shortmess = 'aoOstTWIcCFsS'
  vim.o.showmode = false
  vim.o.report = 1000000
  vim.o.undolevels = 1000
  vim.o.swapfile = false
end

local function keys(list)
  local parts = {}
  for _, key in ipairs(list) do
    parts[#parts + 1] = key == '<' and '<lt>' or key
  end
  local text = table.concat(parts)
  return vim.api.nvim_replace_termcodes(text, true, true, true)
end

local function feed(text)
  vim.api.nvim_feedkeys(text, 'ntx', false)
end

local function line_text(line)
  return vim.api.nvim_buf_get_lines(0, line, line + 1, false)[1] or ''
end

local function char_column(line, byte)
  return vim.str_utfindex(line_text(line), 'utf-32', byte, false)
end

local function before(a, b)
  return a[1] < b[1] or (a[1] == b[1] and a[2] < b[2])
end

-- Show the text of a case in a fresh buffer with no history, with the cursor
-- at the start of the case.
local function prepare(case)
  local old = vim.api.nvim_get_current_buf()
  vim.cmd('enew!')
  vim.api.nvim_buf_delete(old, { force = true })
  vim.bo.undolevels = -1
  local lines = vim.split(case.text, '\n', { plain = true })
  vim.api.nvim_buf_set_lines(0, 0, -1, false, lines)
  vim.bo.undolevels = 1000
  vim.bo.modified = false

  local byte = vim.str_byteindex(lines[case.line + 1], 'utf-32', case.column, false)
  vim.api.nvim_win_set_cursor(0, { case.line + 1, byte })
  vim.fn.setreg('/', '')
  vim.fn.setreg('"', '')
  vim.v.searchforward = 1
end

-- Return the result of a case after its keys.
local function finish()
  local mode = vim.api.nvim_get_mode().mode
  local cursor = vim.api.nvim_win_get_cursor(0)
  local result = {
    mode = mode,
    text = table.concat(vim.api.nvim_buf_get_lines(0, 0, -1, false), '\n'),
    cursor = { cursor[1] - 1, char_column(cursor[1] - 1, cursor[2]) },
  }
  if mode == 'v' or mode == 'V' then
    local anchor = vim.fn.getpos('v')
    local ends = { cursor = result.cursor }
    ends.anchor = { anchor[2] - 1, char_column(anchor[2] - 1, anchor[3] - 1) }
    local start = before(ends.anchor, ends.cursor) and ends.anchor or ends.cursor
    if mode == 'V' then
      start = { start[1], 0 }
    end
    result.start = start
    feed('y')
    result.yank = vim.fn.getreg('"')
  end
  -- Leave any mode for the next case.
  feed(vim.api.nvim_replace_termcodes('<C-\\><C-n>', true, false, true))
  return result
end

if vim.g.vim_diff_child then
  setup()
  vim.o.mouse = 'a'
  vim.o.wrap = false
  vim.o.laststatus = 0
  -- The time between two clicks does not depend on the load of the host.
  vim.o.mousetime = 60000
  return { prepare = prepare, finish = finish }
end

local function run(case)
  prepare(case)
  feed(keys(case.keys))
  return finish()
end

-- The Neovim that runs the cases with pointer events, once one needs it.
local child

local function request(...)
  return vim.rpcrequest(child, ...)
end

local function start_child()
  child = vim.fn.jobstart({ vim.v.progpath, '--clean', '--embed', '-n' }, { rpc = true })
  request('nvim_ui_attach', 80, 24, {})
  local load = 'vim.g.vim_diff_child = true; vim_diff = dofile(...)'
  request('nvim_exec_lua', load, { arg[0] })
end

local ACTIONS = { LeftMouse = 'press', LeftDrag = 'drag', LeftRelease = 'release' }

-- Read a pointer event such as "<LeftDrag 2 10>".
local function pointer(key)
  local name, row, column = key:match('^<(%a+) (%d+) (%d+)>$')
  if name then
    return ACTIONS[name], tonumber(row), tonumber(column)
  end
end

local function has_pointer(case)
  for _, key in ipairs(case.keys) do
    if pointer(key) then
      return true
    end
  end
  return false
end

-- Send one pointer event, and wait until Neovim has run it. Neovim joins the
-- drags that wait together into one, and it runs input before a request that
-- is not fast.
local function send_pointer(action, row, column)
  request('nvim_input_mouse', 'left', action, '', 0, row, column)
  request('nvim_eval', '0')
end

local function run_pointer(case)
  if not child then
    start_child()
  end
  -- A click on a cell that no case uses starts a new count of clicks.
  send_pointer('press', 22, 79)
  send_pointer('release', 22, 79)
  request('nvim_exec_lua', 'vim_diff.prepare(...)', { case })
  for _, key in ipairs(case.keys) do
    local action, row, column = pointer(key)
    if action then
      send_pointer(action, row, column)
    else
      request('nvim_input', key == '<' and '<lt>' or key)
      request('nvim_eval', '0')
    end
  end
  return request('nvim_exec_lua', 'return vim_diff.finish()', {})
end

setup()
local cases = vim.json.decode(read(arg[1]))
local results = {}
for index, case in ipairs(cases) do
  local ok, result = pcall(has_pointer(case) and run_pointer or run, case)
  if not ok then
    result = { error = tostring(result) }
  end
  results[index] = result
end
write(arg[2], vim.json.encode(results))
if child then
  vim.fn.jobstop(child)
end
vim.cmd('qa!')
