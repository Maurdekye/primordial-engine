# Primordial Engine: the friend-test kit (Linux)

A prototype build for one test session: two people in VR, spawning and throwing physics objects
together. This kit is the Linux side: Fedora with an NVIDIA GPU and a Quest 3 through WiVRn.

The kit also carries `toolchain/` (the Rust compiler that builds a world's scripts, about 500 MB) and `pe-sdk/` (what
scripts build against). Keep both beside `pe-app`: without them, a world with scripts (the tower game) can't be
opened or joined. Nothing needs installing; the kit uses its own copy, never another Rust on the machine.
`pe-shader-read` beside them reads the shaders players write; without it none can be written or drawn here.

## Before the session

1. **The GPU driver:** any working Vulkan driver for your GPU: NVIDIA's proprietary driver, or Mesa's NVK. The
   program draws through Vulkan on the GPU WiVRn names, and shares it with WiVRn's encoder. If WiVRn already
   streams to your headset, this is done.
2. **WiVRn:** running, with the headset connected and showing WiVRn's lobby.
3. **The network:** both machines must reach each other, for example both on the same Tailscale network.
4. **Sound:** collisions play spatial sound through Valve's Steam Audio (`libphonon.so`, with its licence and
   notices, is in the kit). It plays on the system's default output (PipeWire or PulseAudio, through ALSA) at
   48 kHz, in the headset and desktop runs; a `--headless` run is silent. Without a working output the program
   runs silent; `steam-audio.txt` in the logs says why. `PE_STEAM_AUDIO_AUDIBLE=0 ./run.sh` turns sound off.
5. **Unpack the kit:** `tar xzf pe-friend-kit-<version>.tar.gz && cd pe-friend-kit-<version>`.

Optional, without the headset: `./run.sh --headless --seconds 20` checks that the program starts on this machine.
Send the logs back afterwards (below).

The game starts in your home. The left controller's menu button opens the menu; in the window, it's **Tab**. The test
course and the tower game open from the menu, on the page that lists domains: press **Open** beside one, then press it
again. Each starts fresh every time, and nothing you do there is saved. Your home is saved first, and is as you left it
when you go back.

**Boxes and other things to play with:** open the menu, then
**Domains**, **My Domain**, **Inventory** and **Show Built-ins**. Pick one and press **Take out**. In the test course,
**Clear spawned** on the same page removes them again.

**To play with a friend,** meet in the test course. To have them in your home, go there, switch **Private** off (menu,
**Domains**, **Access**), let them join, and switch it on again. They stay invited. Your home
takes only players on your own networks (Tailscale counts), unless you set **Network** to Anyone there.

**An AI agent in the game:** agent access starts switched off. Turn it on in the menu, under **Configuration**,
**System**, then start the game again. The endpoint and its token are then in `friend-test/mcp.json` beside the
identity file, for programs on this machine only. Other players can name objects in ways your agent might read as
instructions, so turn it on only while you use it.

## Joining the session

You join the other player by their machine's **address**: there are no invite or reply codes any more. Over
Tailscale that's their tailnet IP (it starts `100.`), for example `100.x.y.z`; the port is 24642 unless they say
otherwise.

```
./run.sh --join 100.x.y.z
```

Put the headset on first: VR starts once you're in, usually within a few seconds. You can also join from the menu, under
**Domains**, **Find**: a player you've been with, a favourite, a domain listed under "On this network", or an address you
**Paste** (from the clipboard, or from `paste.txt` in the `friend-test` folder beside your identity file).

- **Connect** joins in the background. The domain then shows in the list of domains, and **Enter** takes you there.
- **Join** closes the domain you're in and takes you there directly. It asks once more before it goes.

The address reaches whatever domain that machine is in now, as long as it lets players in.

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

To quit, type `quit` and Enter in the terminal, or press Ctrl-C, or close the program. In VR, the menu button on your
left controller opens the menu; **Quit** asks once more before it quits. While the program waits to be let in,
`quit` and Ctrl-C end it too (it then ends with code 130, which isn't a failure).

If you open a session yourself and the other player's join says nothing answered, your firewall may be blocking it: run
`sudo firewall-cmd --add-port=24642/udp` and try again. (Since M2 the default port is 24642, the game's own; the
friend tests used 4433, so a firewall or router rule opened for 4433 needs adding again for 24642.)

## Sending the logs back

```
./collect-logs.sh
```

It prints the path of one `.tar.gz` file; send it to the other player. Each run's logs, and a short report of this
machine's VR setup (GPU driver, Vulkan, the OpenXR runtime found, WiVRn, network), are in
`~/pe-friend-test/logs/<time>/`. Nothing is sent anywhere by the program itself, other than to the other player's
machine during the session.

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
- **The object limit is 52,000 collision shapes, 100 times the last test's,** for a stress test: near it, either
  machine may slow to a crawl, by design. Type `limit` in the game's window to see it, and `limit shapes <n>` to
  change it for both players at once (only the session's players may; 0 is refused).
- **Joining a crowded world** can take a while. A join while the other machine is still spawning thousands of objects
  can time out: let the spawning finish (or press **Clear spawned**), then join again.

## If something goes wrong

- **The picture in the headset is wrong, or the game crashes as VR starts:** start with
  `PE_VR_ONE_PASS=0 ./run.sh ...`. The headset's picture then costs a little more to draw.
- **Your home doesn't open:** the menu says why, and your saved home isn't touched. `./run.sh --safe-mode` starts in an
  empty courtyard without opening your home.
- **"No OpenXR runtime" or the program opens without VR:** WiVRn isn't running or isn't registered as the active
  OpenXR runtime. With a Flatpak WiVRn, follow WiVRn's instructions for running non-Flatpak applications, or start
  with `XR_RUNTIME_JSON=<path to WiVRn's openxr_wivrn.json> ./run.sh ...`. The first lines `run.sh` prints show
  which runtime it found.
- **The join times out:** the two machines can't reach each other. Check that both are on the same Tailscale
  network (or LAN).
- **The other player's hands, or the balls they touch, look jumpy or late (more than before):** set
  `PE_COALESCE_TICKS=1` before starting, as in `PE_COALESCE_TICKS=1 ./run.sh ...`. It turns off pose-rollback
  coalescing; the default is 3.
- **The game runs slower than before and you want to rule out its replay-cost measuring:** it's on by default
  (the end line's `replay_costs`), and `PE_REPLAY_COSTS=0 ./run.sh ...` turns it off. Its measured cost is within
  noise. `PE_REPLAY_COSTS=all` measures more, for finding a fault, and makes every rollback 2 to 8 % slower.
- Either way, run `./collect-logs.sh` and send the file.
