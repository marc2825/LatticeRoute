// Local synthetic example verified with latticeroute judge.
window.latticeDemo = {
  "name": "合成市場 · 混在プールの2経路スワップ",
  "instance": {
    "version": 1,
    "problem": {
      "kind": "market",
      "data": {
        "market": {
          "token_count": 4,
          "pools": [
            {
              "kind": "constant_product",
              "data": {
                "tokens": [
                  0,
                  2
                ],
                "reserves": [
                  "1000000",
                  "1060000"
                ],
                "fee_bps": 20
              }
            },
            {
              "kind": "concentrated",
              "data": {
                "tokens": [
                  2,
                  1
                ],
                "fee_ppm": 500,
                "tick_spacing": 200,
                "state": {
                  "tick": 0,
                  "sqrt_price_x96": "79228162514264337593543950336",
                  "liquidity": "1000000",
                  "balances": [
                    "2000000",
                    "2000000"
                  ]
                },
                "window": {
                  "first_word": -1,
                  "last_word": 0,
                  "ticks": []
                }
              }
            },
            {
              "kind": "concentrated",
              "data": {
                "tokens": [
                  0,
                  3
                ],
                "fee_ppm": 500,
                "tick_spacing": 200,
                "state": {
                  "tick": 0,
                  "sqrt_price_x96": "79228162514264337593543950336",
                  "liquidity": "1000000",
                  "balances": [
                    "2000000",
                    "2000000"
                  ]
                },
                "window": {
                  "first_word": -1,
                  "last_word": 0,
                  "ticks": []
                }
              }
            },
            {
              "kind": "constant_product",
              "data": {
                "tokens": [
                  3,
                  1
                ],
                "reserves": [
                  "1000000",
                  "1040000"
                ],
                "fee_bps": 20
              }
            },
            {
              "kind": "constant_product",
              "data": {
                "tokens": [
                  0,
                  1
                ],
                "reserves": [
                  "1000000",
                  "800000"
                ],
                "fee_bps": 20
              }
            },
            {
              "kind": "constant_product",
              "data": {
                "tokens": [
                  2,
                  3
                ],
                "reserves": [
                  "1000000",
                  "990000"
                ],
                "fee_bps": 20
              }
            }
          ]
        },
        "objective": {
          "kind": "swap",
          "token_in": 0,
          "token_out": 1,
          "input": {
            "exact": "400000"
          }
        },
        "limits": {
          "max_routes": 2,
          "max_pools": 4,
          "max_hops_per_route": 2
        },
        "charges": {
          "fixed_transaction": "30",
          "fixed_per_route": "8",
          "fixed_per_pool": "5"
        }
      }
    }
  },
  "submission": {
    "version": 1,
    "proposal": {
      "status": "candidate",
      "plan": {
        "kind": "costed",
        "data": {
          "routes": [
            {
              "swaps": [
                {
                  "pool": 2,
                  "token_in": 0,
                  "amount_in": "0x186a0",
                  "min_amount_out": "0x162f3"
                },
                {
                  "pool": 3,
                  "token_in": 3,
                  "amount_in": "0x162f3",
                  "min_amount_out": "0x151c7"
                }
              ]
            },
            {
              "swaps": [
                {
                  "pool": 0,
                  "token_in": 0,
                  "amount_in": "0x493e0",
                  "min_amount_out": "0x3ba0e"
                },
                {
                  "pool": 1,
                  "token_in": 2,
                  "amount_in": "0x3ba0e",
                  "min_amount_out": "0x2fe77"
                }
              ]
            }
          ]
        }
      }
    }
  },
  "judgment": {
    "status": "verified",
    "score": {
      "negative": false,
      "magnitude": "0x44ffc"
    },
    "evaluation": {
      "kind": "market",
      "data": {
        "gross": {
          "score": {
            "output": "0x4503e"
          },
          "spent_input": "0x61a80",
          "final_balances": [
            "0x0",
            "0x4503e",
            "0x0",
            "0x0"
          ],
          "final_reserves": [
            [
              "0x13d620",
              "0xc7292"
            ],
            [
              "0x223e8e",
              "0x1b8609"
            ],
            [
              "0x200b20",
              "0x1d218d"
            ],
            [
              "0x10a533",
              "0xe8cb9"
            ],
            [
              "0xf4240",
              "0xc3500"
            ],
            [
              "0xf4240",
              "0xf1b30"
            ]
          ],
          "fee_numerators": [
            "0x632ea0",
            "0x0",
            "0x12c4b0",
            "0x1bbafc"
          ],
          "pools_used": 4
        },
        "charges": {
          "gas_units": "0x0",
          "gas": "0x0",
          "fixed": "0x42",
          "total": "0x42"
        },
        "net": {
          "negative": false,
          "magnitude": "0x44ffc"
        },
        "routes_used": 2,
        "capital_for_trading": "0x61a80",
        "concentrated_states": [
          {
            "pool": 1,
            "state": {
              "sqrt_price_x96": "0xcdc4cd69250e4d4d1827776a",
              "tick": -4369,
              "liquidity": "0xf4240",
              "balances": [
                "0x223e8e",
                "0x1b8609"
              ]
            }
          },
          {
            "pool": 2,
            "state": {
              "sqrt_price_x96": "0xe8bce3d9b0fc49af4f4e3034",
              "tick": -1906,
              "liquidity": "0xf4240",
              "balances": [
                "0x200b20",
                "0x1d218d"
              ]
            }
          }
        ],
        "initialized_ticks_crossed": 0
      }
    }
  }
};
