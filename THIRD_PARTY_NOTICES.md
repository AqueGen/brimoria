# Third-party notices

## ccswap 1.2.0

The Windows legacy importer follows the saved-account layouts, identity fields and session custody markers in ccswap 1.2.0 (`paths.py`, `switcher.py`, `credentials.py`, `codex.py` and `codex_session.py`). Source package: https://pypi.org/project/ccswap/1.2.0/.

The Claude usage read schedule (180 s active, 600 s inactive, 360 s floor after a 429, x1.5 growth up to 1800 s within an hour of a 429, Retry-After plus 60 s) follows the measured cadence policy in ccswap 1.2.0 `poll_policy.py`.

MIT License

Copyright (c) 2026 Ehsanur Rahman Rhythm and ccswap contributors
Copyright (c) 2026 Onur Cetinkol (claude-swap, the project ccswap began from)

The MIT license text below applies to this notice as well.

## claude-swap 1.2.0

The Claude path/lock contract, shared credential-field composition, usage parsing, refresh grant handling and session-record inspection were adapted with reference to claude-swap 1.2.0 (`claude_swap/paths.py`, `claude_locks.py`, `credentials.py`, `oauth.py`, `process_detection.py`). Source package: https://pypi.org/project/claude-swap/1.2.0/.

MIT License

Copyright (c) 2026 Onur Cetinkol

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
