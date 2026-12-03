// tests/apple_restart.rs が子プロセスとして動かす CoreMIDI の仮想の送り元。
// 用意ができたら 1 行出し、標準入力の 1 行ごとにノートオンを 1 件送る。標準入力が閉じたら終わる。

#include <CoreMIDI/CoreMIDI.h>
#include <stdio.h>

int main(void) {
    MIDIClientRef client = 0;
    MIDIEndpointRef source = 0;
    if (MIDIClientCreate(CFSTR("fandhe-midi-test"), NULL, NULL, &client) != noErr ||
        MIDISourceCreateWithProtocol(client, CFSTR("fandhe-midi-test"), kMIDIProtocol_1_0,
                                     &source) != noErr) {
        return 1;
    }
    puts("ready");
    fflush(stdout);
    char line[8];
    while (fgets(line, sizeof line, stdin) != NULL) {
        MIDIEventList list;
        const UInt32 note_on = 0x20903C64;
        MIDIEventPacket *packet = MIDIEventListInit(&list, kMIDIProtocol_1_0);
        MIDIEventListAdd(&list, sizeof list, packet, 0, 1, &note_on);
        if (MIDIReceivedEventList(source, &list) != noErr) {
            return 1;
        }
    }
    return 0;
}
