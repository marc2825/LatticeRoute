"""Read selected historical Ethereum V2 pool reserves with public archive RPC."""

import argparse
from datetime import datetime, timezone
import json
import re
import subprocess
from urllib.parse import urlsplit


RPC = "https://eth.drpc.org"
BLOCKS = (19_000_100, 19_000_400)
TOKENS = [
    ("DAI", "0x6b175474e89094c44da98b954eedeac495271d0f", 18),
    ("USDC", "0xa0b86991c6218b36c1d19d4a2e9eb0ce3606eb48", 6),
    ("WETH", "0xc02aaa39b223fe8d0a0e5c4f27ead9083c756cc2", 18),
]
# Each token list follows the pair's address-sorted token0/token1 order.
PAIRS = [
    ("Uniswap V2", "0xb4e16d0168e52d35cacd2c6185b44281ec28c9dc", (1, 2)),
    ("SushiSwap V2", "0x397ff1542f962076d0bfe58ea045ffa2d347aca0", (1, 2)),
    ("Uniswap V2", "0xa478c2975ab1ea89e8196811f51a7b7ade33eb11", (0, 2)),
    ("SushiSwap V2", "0xc3d03e4f041fd4cd388c549ee2a29a9e5075882f", (0, 2)),
]


def rpc_source(rpc):
    source = urlsplit(rpc)
    if source.scheme != "https" or not source.hostname:
        raise ValueError("the archive RPC URL must use HTTPS")
    return f"https://{source.hostname}"


class RpcError(ValueError):
    pass


def read(method, params, rpc=RPC):
    if method not in {"eth_chainId", "eth_getBlockByNumber", "eth_getBlockByHash", "eth_getLogs", "eth_call"}:
        raise ValueError(f"unsupported read-only method {method}")
    source = rpc_source(rpc)
    payload = json.dumps({"jsonrpc": "2.0", "id": 1, "method": method, "params": params})
    response = subprocess.run([
        "curl", "--disable", "--fail", "--silent", "--show-error", "--proto", "=https",
        "--max-time", "25", "--retry", "2", "--header", "Content-Type: application/json",
        "--data", payload, "--", rpc,
    ], capture_output=True, check=False)
    if response.returncode:
        status = re.search(rb"returned error: ([1-5][0-9]{2})\b", response.stderr)
        reason = f"HTTP {status[1].decode()}" if status else f"curl exit {response.returncode}"
        raise RpcError(f"{source} {method} failed ({reason})")
    try:
        result = json.loads(response.stdout)
    except (UnicodeDecodeError, json.JSONDecodeError):
        raise RpcError(f"{source} {method} returned invalid JSON") from None
    if not isinstance(result, dict) or result.get("id") != 1 or "result" not in result:
        raise RpcError(f"{source} {method} returned no RPC result")
    return result["result"]


def read_pair(block_hash, venue, address, tokens, rpc):
    def call(destination, selector):
        block = {"blockHash": block_hash, "requireCanonical": True}
        return read("eth_call", [{"to": destination, "data": "0x" + selector}, block], rpc)

    return capture_pair(call, venue, address, tokens)


def capture_pair(call, venue, address, tokens):
    for token, selector in zip(tokens, ("0dfe1681", "d21220a7")):
        expected = "0x" + TOKENS[token][1][2:].rjust(64, "0")
        if call(address, selector).lower() != expected:
            raise ValueError(f"Unexpected token for {address}")
    data = call(address, "0902f1ac")
    if not re.fullmatch(r"0x[0-9a-fA-F]{192}", data):
        raise ValueError(f"Invalid getReserves result for {address}")
    x, y, timestamp = (int(data[index:index + 64], 16) for index in (2, 66, 130))
    if not (0 < x < 1 << 112 and 0 < y < 1 << 112 and timestamp < 1 << 32):
        raise ValueError(f"Out-of-range getReserves result for {address}")
    return {
        "venue": venue, "address": address, "tokens": list(tokens),
        "reserves": [str(x), str(y)], "fee_bps": 30,
        "raw_get_reserves": data,
    }


def capture(height, rpc=RPC):
    if height < 0:
        raise ValueError("block height must be nonnegative")
    source = rpc_source(rpc)
    if int(read("eth_chainId", [], rpc), 16) != 1:
        raise ValueError("Expected Ethereum mainnet")
    block = read("eth_getBlockByNumber", [hex(height), False], rpc)
    if int(block["number"], 16) != height:
        raise ValueError(f"Expected block {height}, got {block['number']}")
    return {
        "chain_id": 1, "source": source, "block": height, "hash": block["hash"],
        "timestamp_utc": datetime.fromtimestamp(int(block["timestamp"], 16), timezone.utc).isoformat(),
        "base_fee_per_gas_wei": str(int(block["baseFeePerGas"], 16)),
        "tokens": [{"symbol": name, "address": address, "decimals": decimals}
                   for name, address, decimals in TOKENS],
        "pools": [read_pair(block["hash"], *pair, rpc) for pair in PAIRS],
    }


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("block", type=int)
    parser.add_argument("--rpc", default=RPC)
    options = parser.parse_args()
    print(json.dumps(capture(options.block, options.rpc), indent=2))
