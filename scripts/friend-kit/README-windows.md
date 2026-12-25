# Primordial Engine: the friend test on Windows

The Windows side of the friend test: this PC opens the session in VR, and the friend joins from Linux (README.md).

The kit also carries `toolchain/` (the Rust compiler that builds a world's scripts, about 440 MB) and `pe-sdk/` (what
scripts build against). Keep both beside `pe-app.exe`: without them, a world with scripts (the tower game) can't be
opened or joined. Nothing needs installing; the kit uses its own copy, never another Rust on the machine.
`pe-shader-read.exe` beside them reads the shaders players write; without it none can be written or drawn here.

## Before the session

1. **The headset's OpenXR runtime** is the active one (SteamVR, Virtual Desktop or the Oculus app). The first lines
   `run-windows.ps1` prints show which one it found.
2. **The firewall:** on the first run, Windows asks whether Primordial Engine may use the network. Allow it for
   the network type the launcher names (Private or Public) **before** putting the headset on. If you missed it, the friend's join says nothing answered: Windows
   Security, then Firewall & network protection, then "Allow an app through firewall". The launcher says so
   on every run while no allow rule for its `pe-app.exe` exists, or while a block rule does, and names your
   network's type (Private or Public). Each new kit's `pe-app.exe` is a new program to Windows, so it asks again.
   The session must go over a network the launcher lists as "allowed" (on this PC, Ethernet or Tailscale, both
   Private); a "blocked" Public network beside it is fine.
3. **The network:** both machines on the same Tailscale network (or LAN).
4. **Sound:** collisions play spatial sound through Valve's Steam Audio (`phonon.dll`, with its licence and
   notices, is in this folder), on Windows' default output device, in the headset and `-Window` runs; a
   `-Headless` run is silent. Without an output device the program runs silent; `steam-audio.txt` in the logs
   says why. `$env:PE_STEAM_AUDIO_AUDIBLE = '0'` before the launcher turns sound off.

## Starting

In PowerShell, in this folder:

```
powershell -ExecutionPolicy Bypass -File .\run-windows.ps1
```

It starts in your home, in VR. The left controller's menu button opens the menu; in the window, it's **Tab**. The test
course and the tower game open from the menu, on the page that lists domains: press **Open** beside one, then press it
again. Each starts fresh every time, and nothing you do there is saved. Your home is saved first, and is as you left it
when you go back.

**To play with a friend,** open the test course first. There are no invite codes any more:
the friend joins by this PC's **address**. Over Tailscale that's this PC's tailnet IP (`tailscale ip -4` prints it;
it starts `100.`), and the port is 24642. You'll see "<player> is joining by your address…" and then "<player> joined
the session." in this window and in VR.

**Boxes and other things to play with:** open the menu, then
**Domains**, **My Domain**, **Inventory** and **Show Built-ins**. Pick one and press **Take out**. In the test course,
**Clear spawned** on the same page removes them again.

To have a friend in your home, go there, switch **Private** off (menu, **Domains**, **Access**), let them join, and switch
it on again. They stay invited. Your home
takes only players on your own networks (Tailscale counts), unless you set **Network** to Anyone there.

> **New domains are open to anyone on the internet.** The test course, the tower game and any other domain you open can
> be joined by anyone who can reach this PC's address, without asking you. A visitor has the same rights as you there.
> They can:
>
> - add, change and delete anything that isn't protected
> - add scripts, which your PC compiles and runs
> - hear you while your microphone is on (it starts on)
> - see your name: your Steam name, else your PC's account name, else the PC's own name
> - change who may join, so they can open the domain again after you've closed it
> - remove you from the domain with a changed version of the game (the menu has no button for it yet)
>
> **To change it,** open the menu, then **Domains**, then **Access**. **Network: LAN and VPN** takes only players on your
> own networks (Tailscale counts), and **Joinable: Off** lets nobody in. Both apply to new visitors only: someone who is
> already in stays. This PC keeps your last choice for the domains you open later. **Mic** in the menu turns your
> microphone off.
>
> **Your home is different.** It starts Private, so only players you invite can join it, and it stays at LAN and VPN
> unless you choose Anyone while you're in it. A player you've let into it can change both too; Private is then kept as
> they left it, the network level only for that visit.
>
> Worlds made by other players can contain flashing lights. If you're sensitive to them, enter unknown domains with care.

The left controller's menu button opens and closes the menu. **Quit** in the menu asks once more before it quits, or
type `quit` in this window. If you restart the game from the menu, this window stays until the last run ends.

Other ways: `-Window` (the desktop window, no VR), `-Headless` (no window, a check), `-Join <address>` (join
someone else's session at that address, an IP or a name). Any other pe-app option passes through.

**Configuration** in the menu restarts the game in VR or on the desktop, picks the VR program (SteamVR, Virtual Desktop and so
on) for the next start, sets the game's sound, and opens the logs folder.

**An AI agent in the game:** agent access starts switched off. Turn it on in the menu, under **Configuration**,
**System**, then start the game again. The endpoint and its token are then in `friend-test/mcp.json` beside the
identity file, for programs on this machine only. Other players can name objects in ways your agent might read as
instructions, so turn it on only while you use it.

## Known limits

- **After a network drop,** everybody plays on. The other player comes back within about a second of the link
  returning, and what you did apart is merged, as long as nobody closes their game meanwhile.
- **If a player's game closes or crashes,** they start it again and go back in the same way they joined, as long as
  somebody is still there. What they had built is still there too, as far as it had reached the others.
- **If one machine runs slower than real time,** the game agrees on the shared world later on that machine, by
  however far behind it is. Nothing stops, and the other player keeps moving. A short hitch adds about 1.5 s and
  recovers in a few seconds. At about 10 s behind, the game skips ahead; **Catch up** in the menu does that sooner.
- **Scripts aren't saved with a domain yet.** When it closes, its scripts are gone, and so is what they remembered. The
  objects stay.
- **Throwing:** a throw leaves with your hand's real speed and direction, with no top speed. Only your grip strength
  (110 N) limits it, so a light ball goes as fast as you swing, and a heavy object leaves slower.
- **Walls and floors:** held and thrown objects can pass through them. A held ball pushed into the floor sinks about
  4 cm into it. Pushing your hand through a thin wall (2 cm) while holding a ball can pull the ball through. A throw
  is stopped by fixed walls up to about 50 m/s.
- **Two hands:** a two-hand grab is held by one hand at a time. When you let go with one hand, the object stays in
  the other.
- **Fast swings:** a held object swung into a light one can send it off at up to about twice the swing speed. Your
  empty hand still pushes things at 10 m/s at most.

## If something goes wrong

- **The picture in the headset is wrong, or the game crashes as VR starts:** set `$env:PE_VR_ONE_PASS = 0` in the
  PowerShell window before starting. The headset's picture then costs a little more to draw.
- **Your home doesn't open:** the menu says why, and your saved home isn't touched. `.\run-windows.ps1 --safe-mode`
  starts in an empty courtyard without opening your home.
- **The other player's hands, or the balls they touch, look jumpy or late (more than before):** set
  `$env:PE_COALESCE_TICKS = 1` in the PowerShell window before starting. It turns off pose-rollback coalescing; the
  default is 3.
- **The game runs slower than before and you want to rule out its replay-cost measuring:** it's on by default
  (the end line's `replay_costs`), and `$env:PE_REPLAY_COSTS = 0` before starting turns it off. Its measured cost
  is within noise. `all` measures more, for finding a fault, and makes every rollback 2 to 8 % slower.
- **The object limit is 52,000 collision shapes, 100 times the last test's,** for a stress test: near it, either
  machine may slow to a crawl, by design. Type `limit` in the game's window to see it, and `limit shapes <n>` to
  change it for both players at once (only the session's players may; 0 is refused).
- **Joining a crowded world** can take a while. A join while the other machine is still spawning thousands of objects
  can time out: let the spawning finish (or press **Clear spawned**), then join again.

## The logs

Each run writes `%LOCALAPPDATA%\Primordial Engine\friend-test\logs\<time>\`: this machine's VR setup
(`system.txt`), pe-app's log, the cut log, the tick trace, the Steam Audio metrics (`steam-audio.txt`) and stderr.

With `PE_RECORD_MOVES=1` set before the start script, a run also writes `moves.txt`: your own head pose and stick, one
line a frame (the developers' move recorder). It holds nothing about other players and is sent nowhere; it is only in
the logs folder you collect.
