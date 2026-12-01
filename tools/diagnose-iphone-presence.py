#!/usr/bin/python3
"""Read-only RPA-resolution diagnostic. Never prints pairing keys or other devices' addresses."""
import argparse
import configparser
from pathlib import Path
import re
import sys

from cryptography.hazmat.primitives.ciphers import Cipher, algorithms, modes


def resolves(key, address):
    raw = bytes.fromhex(address.replace(':', ''))
    if len(raw) != 6 or raw[0] & 0xc0 != 0x40:
        return False
    # Bluetooth ah(): the displayed prand is the first three address octets.
    result = Cipher(algorithms.AES(key), modes.ECB()).encryptor().update(bytes(13) + raw[:3])
    return result[-3:] == raw[3:]


def self_test():
    # Published Bluetooth ah test vector, not a device key.
    key = bytes.fromhex('ec0234a357c8ad05341010a60a397d9b')
    assert resolves(key, '70:81:94:0D:FB:AA')
    assert not resolves(key, '70:81:94:0D:FB:AB')
    assert not resolves(key, 'C0:81:94:0D:FB:AA')
    print('PASS: Bluetooth ah test vector, mismatch and non-RPA rejection')


def kernel_presence(folder, name, identity):
    try:
        lines = (folder / name).read_text().splitlines()
    except OSError:
        return 'unavailable'
    # Only the boolean is printed; debugfs lines may contain private keys.
    return 'yes' if any(identity.lower() in line.lower() for line in lines) else 'no'


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--self-test', action='store_true')
    parser.add_argument('--info', type=Path)
    parser.add_argument('--log', type=Path)
    parser.add_argument('--controller', default='hci0')
    args = parser.parse_args()
    if args.self_test:
        self_test()
        return
    if args.info is None or args.log is None:
        parser.error('--info and --log are required')
    if not re.fullmatch(r'hci[0-9]+', args.controller):
        parser.error('invalid controller name')
    config = configparser.ConfigParser(interpolation=None)
    try:
        with args.info.open() as file:
            config.read_file(file)
        key = bytes.fromhex(config['IdentityResolvingKey']['Key'])
    except (OSError, KeyError, ValueError, configparser.Error):
        raise SystemExit('Cannot read a valid IdentityResolvingKey from the supplied info file; run from your root terminal.')
    if len(key) != 16:
        raise SystemExit('Stored identity key has an invalid length.')
    identity = args.info.parent.name
    if not re.fullmatch(r'(?:[0-9a-fA-F]{2}:){5}[0-9a-fA-F]{2}', identity):
        raise SystemExit('The info file must be inside its Bluetooth identity-address directory.')
    addresses = set(re.findall(r'DeviceFound /org/bluez/hci[0-9]+/dev_([0-9A-Fa-f_]{17})', args.log.read_text()))
    matches = []
    for value in addresses:
        address = value.replace('_', ':').upper()
        # Storage uses Bluetooth byte order; also accept the displayed-key convention.
        if resolves(key[::-1], address) or resolves(key, address):
            matches.append(address)
    print('Observed private/device addresses checked:', len(addresses))
    print('Addresses resolving to the paired iPhone:', len(matches))
    for address in sorted(matches):
        print('Matched iPhone RPA:', address)
    folder = Path('/sys/kernel/debug/bluetooth') / args.controller
    print('iPhone identity in kernel IRK store:', kernel_presence(folder, 'identity_resolving_keys', identity))
    print('iPhone identity in controller resolving list:', kernel_presence(folder, 'resolv_list', identity))


if __name__ == '__main__':
    main()
