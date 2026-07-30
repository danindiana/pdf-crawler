#!/bin/bash
# Display the project MOTD (Message of the Day)
# Add to your ~/.bashrc or ~/.zshrc:
# alias pdf-crawler='cd /path/to/pdf-crawler && bash show-motd.sh'

if [ -f "$(dirname "$0")/.motd" ]; then
    cat "$(dirname "$0")/.motd"
else
    echo "Error: .motd file not found"
    exit 1
fi
