// Generated from rust/crates/protocol/proto/planetdesk.proto by scripts/gen-proto.mjs. Do not edit.
export default {
  "nested": {
    "planetdesk": {
      "nested": {
        "v1": {
          "nested": {
            "Envelope": {
              "oneofs": {
                "body": {
                  "oneof": [
                    "hello",
                    "capabilities",
                    "ping",
                    "pong",
                    "captureDescribe",
                    "captureSelect",
                    "captureUpdate",
                    "captureState",
                    "inputTouch",
                    "inputPointer",
                    "inputKey",
                    "inputScroll",
                    "inputGamepad",
                    "clipboardSet",
                    "clipboardNotify",
                    "fileList",
                    "fileStat",
                    "fileRequest",
                    "fileChunk",
                    "fileUpload",
                    "systemAction",
                    "systemMetrics",
                    "processList",
                    "privacyScreenSet",
                    "drawStroke",
                    "drawClear",
                    "drawToggle",
                    "qosReport",
                    "errorReport",
                    "audioControl",
                    "virtualDisplay"
                  ]
                }
              },
              "fields": {
                "seq": {
                  "type": "uint64",
                  "id": 1
                },
                "hello": {
                  "type": "Hello",
                  "id": 10
                },
                "capabilities": {
                  "type": "Capabilities",
                  "id": 11
                },
                "ping": {
                  "type": "Ping",
                  "id": 12
                },
                "pong": {
                  "type": "Pong",
                  "id": 13
                },
                "captureDescribe": {
                  "type": "CaptureDescribe",
                  "id": 20
                },
                "captureSelect": {
                  "type": "CaptureSelect",
                  "id": 21
                },
                "captureUpdate": {
                  "type": "CaptureUpdate",
                  "id": 22
                },
                "captureState": {
                  "type": "CaptureState",
                  "id": 23
                },
                "inputTouch": {
                  "type": "InputTouch",
                  "id": 30
                },
                "inputPointer": {
                  "type": "InputPointer",
                  "id": 31
                },
                "inputKey": {
                  "type": "InputKey",
                  "id": 32
                },
                "inputScroll": {
                  "type": "InputScroll",
                  "id": 33
                },
                "inputGamepad": {
                  "type": "InputGamepad",
                  "id": 34
                },
                "clipboardSet": {
                  "type": "ClipboardSet",
                  "id": 40
                },
                "clipboardNotify": {
                  "type": "ClipboardNotify",
                  "id": 41
                },
                "fileList": {
                  "type": "FileList",
                  "id": 50
                },
                "fileStat": {
                  "type": "FileStat",
                  "id": 51
                },
                "fileRequest": {
                  "type": "FileRequest",
                  "id": 52
                },
                "fileChunk": {
                  "type": "FileChunk",
                  "id": 53
                },
                "fileUpload": {
                  "type": "FileUpload",
                  "id": 54
                },
                "systemAction": {
                  "type": "SystemAction",
                  "id": 60
                },
                "systemMetrics": {
                  "type": "SystemMetrics",
                  "id": 61
                },
                "processList": {
                  "type": "ProcessList",
                  "id": 62
                },
                "privacyScreenSet": {
                  "type": "PrivacyScreenSet",
                  "id": 70
                },
                "drawStroke": {
                  "type": "DrawStroke",
                  "id": 80
                },
                "drawClear": {
                  "type": "DrawClear",
                  "id": 81
                },
                "drawToggle": {
                  "type": "DrawToggle",
                  "id": 82
                },
                "qosReport": {
                  "type": "QosReport",
                  "id": 90
                },
                "errorReport": {
                  "type": "ErrorReport",
                  "id": 91
                },
                "audioControl": {
                  "type": "AudioControl",
                  "id": 100
                },
                "virtualDisplay": {
                  "type": "VirtualDisplay",
                  "id": 101
                }
              }
            },
            "AudioControl": {
              "fields": {
                "enabled": {
                  "type": "bool",
                  "id": 1
                }
              }
            },
            "VirtualDisplay": {
              "fields": {
                "enabled": {
                  "type": "bool",
                  "id": 1
                },
                "width": {
                  "type": "uint32",
                  "id": 2
                },
                "height": {
                  "type": "uint32",
                  "id": 3
                },
                "refreshHz": {
                  "type": "uint32",
                  "id": 4
                }
              }
            },
            "Hello": {
              "fields": {
                "clientName": {
                  "type": "string",
                  "id": 1
                },
                "clientVersion": {
                  "type": "string",
                  "id": 2
                },
                "role": {
                  "type": "uint32",
                  "id": 3
                },
                "sessionId": {
                  "type": "string",
                  "id": 4
                },
                "authToken": {
                  "type": "string",
                  "id": 5
                }
              }
            },
            "Capabilities": {
              "fields": {
                "featureBits": {
                  "type": "uint64",
                  "id": 1
                },
                "features": {
                  "rule": "repeated",
                  "type": "string",
                  "id": 2
                },
                "maxFps": {
                  "type": "uint32",
                  "id": 3
                },
                "maxWidth": {
                  "type": "uint32",
                  "id": 4
                },
                "maxHeight": {
                  "type": "uint32",
                  "id": 5
                },
                "codecs": {
                  "rule": "repeated",
                  "type": "string",
                  "id": 6
                }
              }
            },
            "Ping": {
              "fields": {
                "sentUs": {
                  "type": "uint64",
                  "id": 1
                }
              }
            },
            "Pong": {
              "fields": {
                "sentUs": {
                  "type": "uint64",
                  "id": 1
                },
                "recvUs": {
                  "type": "uint64",
                  "id": 2
                },
                "cursorX": {
                  "type": "float",
                  "id": 3
                },
                "cursorY": {
                  "type": "float",
                  "id": 4
                },
                "capsLock": {
                  "type": "bool",
                  "id": 5
                },
                "numLock": {
                  "type": "bool",
                  "id": 6
                },
                "scrollLock": {
                  "type": "bool",
                  "id": 7
                }
              }
            },
            "CaptureDescribe": {
              "fields": {}
            },
            "DisplayInfo": {
              "fields": {
                "index": {
                  "type": "uint32",
                  "id": 1
                },
                "name": {
                  "type": "string",
                  "id": 2
                },
                "x": {
                  "type": "int32",
                  "id": 3
                },
                "y": {
                  "type": "int32",
                  "id": 4
                },
                "width": {
                  "type": "uint32",
                  "id": 5
                },
                "height": {
                  "type": "uint32",
                  "id": 6
                },
                "refreshHz": {
                  "type": "uint32",
                  "id": 7
                },
                "primary": {
                  "type": "bool",
                  "id": 8
                },
                "deviceName": {
                  "type": "string",
                  "id": 9
                },
                "virtualDisplay": {
                  "type": "bool",
                  "id": 10
                }
              }
            },
            "CaptureSelect": {
              "fields": {
                "displayIndex": {
                  "type": "uint32",
                  "id": 1
                },
                "width": {
                  "type": "uint32",
                  "id": 2
                },
                "height": {
                  "type": "uint32",
                  "id": 3
                },
                "fps": {
                  "type": "uint32",
                  "id": 4
                },
                "bitrateKbps": {
                  "type": "uint32",
                  "id": 5
                },
                "codec": {
                  "type": "string",
                  "id": 6
                },
                "chroma": {
                  "type": "uint32",
                  "id": 7
                },
                "hdr": {
                  "type": "bool",
                  "id": 8
                },
                "windowId": {
                  "type": "uint32",
                  "id": 9
                }
              }
            },
            "CaptureUpdate": {
              "fields": {
                "fps": {
                  "type": "uint32",
                  "id": 1
                },
                "bitrateKbps": {
                  "type": "uint32",
                  "id": 2
                },
                "codec": {
                  "type": "string",
                  "id": 3
                },
                "requestKeyframe": {
                  "type": "bool",
                  "id": 4
                }
              }
            },
            "CaptureState": {
              "fields": {
                "active": {
                  "type": "bool",
                  "id": 1
                },
                "width": {
                  "type": "uint32",
                  "id": 2
                },
                "height": {
                  "type": "uint32",
                  "id": 3
                },
                "fps": {
                  "type": "uint32",
                  "id": 4
                },
                "codec": {
                  "type": "string",
                  "id": 5
                },
                "displays": {
                  "rule": "repeated",
                  "type": "DisplayInfo",
                  "id": 6
                },
                "displayIndex": {
                  "type": "uint32",
                  "id": 7
                },
                "virtualDisplayActive": {
                  "type": "bool",
                  "id": 8
                },
                "virtualDisplaySupported": {
                  "type": "bool",
                  "id": 9
                },
                "virtualDisplayError": {
                  "type": "string",
                  "id": 10
                }
              }
            },
            "TouchPoint": {
              "fields": {
                "id": {
                  "type": "uint32",
                  "id": 1
                },
                "x": {
                  "type": "float",
                  "id": 2
                },
                "y": {
                  "type": "float",
                  "id": 3
                },
                "pressure": {
                  "type": "float",
                  "id": 4
                }
              }
            },
            "InputTouch": {
              "fields": {
                "action": {
                  "type": "uint32",
                  "id": 1
                },
                "points": {
                  "rule": "repeated",
                  "type": "TouchPoint",
                  "id": 2
                },
                "buttons": {
                  "type": "uint32",
                  "id": 3
                },
                "wheel": {
                  "type": "int32",
                  "id": 4
                }
              }
            },
            "InputPointer": {
              "fields": {
                "x": {
                  "type": "float",
                  "id": 1
                },
                "y": {
                  "type": "float",
                  "id": 2
                },
                "buttons": {
                  "type": "uint32",
                  "id": 3
                },
                "absolute": {
                  "type": "bool",
                  "id": 4
                },
                "modifiers": {
                  "type": "uint32",
                  "id": 5
                },
                "relative": {
                  "type": "bool",
                  "id": 6
                },
                "moveDx": {
                  "type": "sint32",
                  "id": 7
                },
                "moveDy": {
                  "type": "sint32",
                  "id": 8
                }
              }
            },
            "InputKey": {
              "fields": {
                "scancode": {
                  "type": "uint32",
                  "id": 1
                },
                "down": {
                  "type": "bool",
                  "id": 2
                },
                "modifiers": {
                  "type": "uint32",
                  "id": 3
                },
                "text": {
                  "type": "string",
                  "id": 4
                }
              }
            },
            "InputScroll": {
              "fields": {
                "dx": {
                  "type": "int32",
                  "id": 1
                },
                "dy": {
                  "type": "int32",
                  "id": 2
                }
              }
            },
            "InputGamepad": {
              "fields": {
                "index": {
                  "type": "uint32",
                  "id": 1
                },
                "buttons": {
                  "type": "uint32",
                  "id": 2
                },
                "leftX": {
                  "type": "float",
                  "id": 3,
                  "options": {
                    "deprecated": true
                  }
                },
                "leftY": {
                  "type": "float",
                  "id": 4,
                  "options": {
                    "deprecated": true
                  }
                },
                "rightX": {
                  "type": "float",
                  "id": 5,
                  "options": {
                    "deprecated": true
                  }
                },
                "rightY": {
                  "type": "float",
                  "id": 6,
                  "options": {
                    "deprecated": true
                  }
                },
                "lt": {
                  "type": "float",
                  "id": 7,
                  "options": {
                    "deprecated": true
                  }
                },
                "rt": {
                  "type": "float",
                  "id": 8,
                  "options": {
                    "deprecated": true
                  }
                },
                "thumbLx": {
                  "type": "int32",
                  "id": 9
                },
                "thumbLy": {
                  "type": "int32",
                  "id": 10
                },
                "thumbRx": {
                  "type": "int32",
                  "id": 11
                },
                "thumbRy": {
                  "type": "int32",
                  "id": 12
                },
                "leftTrigger": {
                  "type": "uint32",
                  "id": 13
                },
                "rightTrigger": {
                  "type": "uint32",
                  "id": 14
                }
              }
            },
            "ClipboardSet": {
              "fields": {
                "text": {
                  "type": "string",
                  "id": 1
                },
                "paste": {
                  "type": "bool",
                  "id": 2
                }
              }
            },
            "ClipboardNotify": {
              "fields": {
                "text": {
                  "type": "string",
                  "id": 1
                },
                "revision": {
                  "type": "uint64",
                  "id": 2
                }
              }
            },
            "FileEntry": {
              "fields": {
                "name": {
                  "type": "string",
                  "id": 1
                },
                "path": {
                  "type": "string",
                  "id": 2
                },
                "isDir": {
                  "type": "bool",
                  "id": 3
                },
                "size": {
                  "type": "uint64",
                  "id": 4
                },
                "mtime": {
                  "type": "uint64",
                  "id": 5
                }
              }
            },
            "FileList": {
              "fields": {
                "path": {
                  "type": "string",
                  "id": 1
                },
                "entries": {
                  "rule": "repeated",
                  "type": "FileEntry",
                  "id": 2
                },
                "error": {
                  "type": "string",
                  "id": 3
                }
              }
            },
            "FileStat": {
              "fields": {
                "exists": {
                  "type": "bool",
                  "id": 1
                },
                "entry": {
                  "type": "FileEntry",
                  "id": 2
                }
              }
            },
            "FileRequest": {
              "fields": {
                "path": {
                  "type": "string",
                  "id": 1
                },
                "offset": {
                  "type": "uint64",
                  "id": 2
                },
                "length": {
                  "type": "uint32",
                  "id": 3
                }
              }
            },
            "FileChunk": {
              "fields": {
                "path": {
                  "type": "string",
                  "id": 1
                },
                "offset": {
                  "type": "uint64",
                  "id": 2
                },
                "total": {
                  "type": "uint64",
                  "id": 3
                },
                "data": {
                  "type": "bytes",
                  "id": 4
                },
                "eof": {
                  "type": "bool",
                  "id": 5
                },
                "error": {
                  "type": "string",
                  "id": 6
                }
              }
            },
            "FileUpload": {
              "fields": {
                "path": {
                  "type": "string",
                  "id": 1
                },
                "offset": {
                  "type": "uint64",
                  "id": 2
                },
                "data": {
                  "type": "bytes",
                  "id": 3
                },
                "truncate": {
                  "type": "bool",
                  "id": 4
                },
                "written": {
                  "type": "uint64",
                  "id": 5
                },
                "error": {
                  "type": "string",
                  "id": 6
                }
              }
            },
            "SystemAction": {
              "fields": {
                "kind": {
                  "type": "Kind",
                  "id": 1
                }
              },
              "nested": {
                "Kind": {
                  "values": {
                    "KIND_UNSPECIFIED": 0,
                    "LOCK": 1,
                    "UNLOCK": 2,
                    "REBOOT": 3,
                    "SHUTDOWN": 4,
                    "SLEEP": 5,
                    "MUTE": 6,
                    "UNMUTE": 7,
                    "TASK_MANAGER": 8,
                    "SHOW_DESKTOP": 9,
                    "SHOW_WINDOWS": 10
                  }
                }
              }
            },
            "SystemMetrics": {
              "fields": {
                "cpuPercent": {
                  "type": "float",
                  "id": 1
                },
                "memUsedMb": {
                  "type": "uint64",
                  "id": 2
                },
                "memTotalMb": {
                  "type": "uint64",
                  "id": 3
                },
                "gpuPercent": {
                  "type": "uint32",
                  "id": 4
                },
                "uptimeS": {
                  "type": "uint64",
                  "id": 5
                }
              }
            },
            "ProcessInfo": {
              "fields": {
                "pid": {
                  "type": "uint32",
                  "id": 1
                },
                "name": {
                  "type": "string",
                  "id": 2
                },
                "cpu": {
                  "type": "float",
                  "id": 3
                },
                "memMb": {
                  "type": "uint64",
                  "id": 4
                }
              }
            },
            "ProcessList": {
              "fields": {
                "processes": {
                  "rule": "repeated",
                  "type": "ProcessInfo",
                  "id": 1
                }
              }
            },
            "PrivacyScreenSet": {
              "fields": {
                "enabled": {
                  "type": "bool",
                  "id": 1
                },
                "message": {
                  "type": "string",
                  "id": 2
                }
              }
            },
            "DrawToggle": {
              "fields": {
                "enabled": {
                  "type": "bool",
                  "id": 1
                }
              }
            },
            "DrawStroke": {
              "fields": {
                "id": {
                  "type": "uint32",
                  "id": 1
                },
                "phase": {
                  "type": "uint32",
                  "id": 2
                },
                "x": {
                  "type": "float",
                  "id": 3
                },
                "y": {
                  "type": "float",
                  "id": 4
                }
              }
            },
            "DrawClear": {
              "fields": {}
            },
            "QosReport": {
              "fields": {
                "rttMs": {
                  "type": "uint32",
                  "id": 1
                },
                "jitterMs": {
                  "type": "uint32",
                  "id": 2
                },
                "lossPermille": {
                  "type": "uint32",
                  "id": 3
                },
                "sendBitrateKbps": {
                  "type": "uint32",
                  "id": 4
                },
                "recvBitrateKbps": {
                  "type": "uint32",
                  "id": 5
                },
                "fps": {
                  "type": "uint32",
                  "id": 6
                },
                "decodeMs": {
                  "type": "uint32",
                  "id": 7
                }
              }
            },
            "ErrorReport": {
              "fields": {
                "code": {
                  "type": "uint32",
                  "id": 1
                },
                "message": {
                  "type": "string",
                  "id": 2
                }
              }
            }
          }
        }
      }
    }
  }
};
