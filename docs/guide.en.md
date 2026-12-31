# OR Network: user guide

[Français](guide.fr.md)

Two computers on the same network: one plays and sends, the other receives,
records or streams. OR Network is installed on both.

## On the computer that sends

1. Install OR Network from the Marketplace and turn it on.
2. In **Settings > Destinations**, add a channel of the type **Plugin** and
   choose OR Network. Choose H.264 if you are not sure of the other computer.
3. Go live with this channel on. Your other channels can stay off: nothing
   leaves the local network by this one.
4. The first time, Windows asks whether OR Network may use the network. Allow
   private networks. Without that, the other computer cannot come in.
5. A notification gives a code of 8 figures.

What is sent is your program: the picture and the mix that a stream would have.
A single source cannot be sent, because OpenRecord does not give it to plugins.

## On the computer that receives

Windows only for now.

1. Install OR Network and turn it on.
2. In **Production**, choose **Add source > Plugin**, then OR Network.
3. Type the code in the settings of the source. The picture comes.
4. For the sound, add OR Network in **Settings > Audio > Sources**.

The code is asked once. The two computers know each other from then on, and
connect again by themselves after a cut or a restart.

## Settings of a source

| Setting | What it does |
|---|---|
| Shows | The program of the other computer, or how this computer sends |
| Computer | The one found, one of the list, or one by its address |
| Address | Such as `192.168.1.20`, or `192.168.1.20:47810` with its port |
| Code of the other computer | The 8 figures, the first time |
| Delay (ms) | How long packets are held back to absorb what the network does: 40 to 2,000 |
| Network | The interface used, for a computer with a cable and Wi-Fi |
| Its sound is the plugin's | With several sources, which one is heard |
| Figures on the picture | Latency, rate, datagrams lost, pictures left out |
| Name of this computer | The name the other one shows |
| Port (UDP) | 47810 unless you change it |

A source that shows **How this computer sends** gives the code, the addresses of
this computer and the computers that receive. Keep it in a scene you do not put
on the air: it can show the code. The port, the name and the network of the
sending are set there, and kept without it.

## Shortcuts

OpenRecord lists two actions of the plugin with your shortcuts:

- **New code**: lets in one more computer. Four can receive at once.
- **Forget the paired computers**: each needs a code again.

## Which delay to choose

100 ms suits a cable. On Wi-Fi, try 200 to 300 when pictures are left out. While
the sound is used, 80 ms are added: OpenRecord asks a plugin for its sound that
much in advance, and the picture waits for it so that both stay together.

## When it does not work

| The source says | What to do |
|---|---|
| Looking for the other computer | It does not send, or the network carries no discovery (some Wi-Fi boxes stop it). Type the address |
| The other computer does not answer | Look at its firewall: UDP, port 47810 |
| The code is not the right one | It changes after 5 wrong tries. Type the one shown now |
| The other computer does not know this one | Use **New code** there |
| Windows cannot decode this stream | Send in H.264, or install the HEVC or AV1 video extension from the Microsoft Store |
| Receiving works on Windows only | This system can send, not receive |

## Limits

See [the README](../README.md#limits).
