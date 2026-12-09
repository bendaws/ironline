import * as fs from 'fs';
import { ensureSignalIdentity } from '../../electron/signal-identity';
import { encryptForDevices, decryptWithRetainedSpks, encryptChannelMessage, decryptChannelMessage } from '../../electron/e2ee-engine';
import { setChannelKey } from '../../electron/channel-keys';
import { SpkCandidateOrder } from '../../electron/spk-candidates';
const [cmd, inFile, outFile] = process.argv.slice(2);
const io = inFile ? JSON.parse(fs.readFileSync(inFile, 'utf8')) : {};
(async () => {
  const { bundle } = await ensureSignalIdentity();
  let out: any = { bundle };
  if (cmd === 'encrypt') {
    const b = io.bundle; const otp = b.one_time_prekeys[0];
    const res = await encryptForDevices(JSON.stringify(io.content), 'node-user', [{ device_id: 'rust-dev', spk_pub_b64: b.signed_prekey.pub_b64, sig_b64: b.signed_prekey.sig_b64, identity_pub_b64: b.identity_key_pub_b64, otp_pub_b64: otp.prekey_pub_b64, otp_id: otp.prekey_id }], 'node-dev', io.conversation);
    setChannelKey(io.channel_id, 1, io.channel_key, new Date(Date.now() + 1e9));
    out = { ...out, envelope: res.envelope_b64, channel: encryptChannelMessage(JSON.stringify(io.content), io.channel_id, { user_id: 'node-user', device_id: 'node-dev' }) };
  } else if (cmd === 'decrypt') {
    const r = await decryptWithRetainedSpks(io.envelope, 'node-dev', new SpkCandidateOrder());
    const ch = decryptChannelMessage({ ...io.channel, channel_id: io.channel_id, sender_identity_pub_b64: io.sender_pub, message_id: 'm-1', sender_user_id: 'rust-user', sender_device_id: 'rust-dev' });
    out = { dm: r, channel: ch };
  }
  fs.writeFileSync(outFile, JSON.stringify(out));
})().catch(e => { console.error(e); process.exit(1); });
